//! Logic for the `system` command.
//!
//! This module provides commands for managing ZoiOS systems, including
//! declarative configuration, system generations, secrets management, and
//! distribution building.

use std::fmt::Write as _;
use std::io::{IsTerminal, Read};

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use colored::Colorize;
use zoi_core::utils::is_zoios;
#[cfg(unix)]
use zoi_system::client::send_request;
use zoi_system::config::load_system_lua;
use zoi_system::dns::DnsSetting;
#[cfg(unix)]
use zoi_system::protocol::{Request, Response};
use zoi_uninstall::plan::{Installed, asked_for, same_package};
use zoi_uninstall::unversioned_manifest_source;

/// The root system management command.
#[derive(Parser, Debug)]
pub struct SystemCommand {
    /// The specific system subcommand to execute.
    #[command(subcommand)]
    pub command: SystemSubcommands
}

impl SystemCommand {
    /// Whether it only runs a program of the user's in the terminal.
    #[must_use]
    pub fn is_interactive(&self) -> bool {
        matches!(
            self.command,
            SystemSubcommands::Distro {
                command: DistroSubcommands::Chroot { .. }
            }
        )
    }
}

/// Available system subcommands.
#[derive(Subcommand, Debug)]
pub enum SystemSubcommands {
    /// Apply a declarative system configuration from system.lua
    Apply {
        /// Path to the system configuration file
        #[arg(default_value = "/etc/zoi/system.lua")]
        file: String,
        /// Apply it even if it breaks the system: it would not start, or
        /// nobody could log in and administer it afterwards
        #[arg(long)]
        anyway: bool,
        /// Show what would change in each part of the system, and change
        /// nothing
        #[arg(long)]
        dry_run: bool
    },
    /// Show what /etc/zoi/system.lua declares differently from an earlier
    /// configuration
    Diff {
        /// Generation ID to compare with (default: the configuration applied
        /// last)
        generation: Option<u32>
    },
    /// Show or change /etc/zoi/system.lua
    #[command(flatten)]
    Declare(crate::cmd::declare::DeclareSubcommands),
    /// List all system generations
    List,
    /// Show current system status and active generation
    Status,
    /// Rollback to a previous system generation
    Rollback {
        /// Generation ID to roll back to
        id: u32,
        /// Restore the btrfs snapshot of / holding that generation instead
        /// of undoing transactions (takes effect at the next boot)
        #[arg(long)]
        snapshot: bool
    },
    /// Manage btrfs snapshots of / (taken before system changes)
    Snapshot {
        /// Snapshot subcommands.
        #[command(subcommand)]
        command: SnapshotSubcommands
    },
    /// Pin a system generation to prevent it from being pruned
    Pin {
        /// Generation ID to pin
        id: u32
    },
    /// Unpin a system generation
    Unpin {
        /// Generation ID to unpin
        id: u32
    },
    /// Manage secrets (hashes and encrypted strings)
    Secret {
        /// Secret subcommands.
        #[command(subcommand)]
        command: SecretSubcommands
    },
    /// Commands for building and managing `ZoiOS` distributions
    Distro {
        /// Distro subcommands.
        #[command(subcommand)]
        command: DistroSubcommands
    },
    /// Show or sign the boot chain for UEFI Secure Boot
    #[command(name = "secure-boot")]
    SecureBoot {
        /// Secure Boot subcommands.
        #[command(subcommand)]
        command: SecureBootSubcommands
    },
    /// Show whether SSH is only reached through Tailscale, or change it
    Tailscale {
        /// Tailscale subcommands.
        #[command(subcommand)]
        command: TailscaleSubcommands
    },
    /// Regenerate the boot files, or boot an entry once
    Boot {
        /// Boot subcommands.
        #[command(subcommand)]
        command: BootSubcommands
    },
    /// Check the files of packages, the boot files and the `SELinux` labels,
    /// and repair what is damaged after asking (also of another system, with
    /// --root)
    Repair {
        /// Show what is wrong and what would be done, and change nothing
        #[arg(long)]
        dry_run: bool
    },
    /// List the kernels in /boot, or remove one kept from an earlier update
    Kernel {
        /// Kernel subcommands.
        #[command(subcommand)]
        command: crate::cmd::kernel::KernelSubcommands
    },
    /// Fix the running kernel without a reboot
    #[command(alias = "live-patch")]
    Livepatch {
        /// Live patching subcommands.
        #[command(subcommand)]
        command: LivepatchSubcommands
    },
    /// Update the devices' own firmware (UEFI, SSDs, docks) through fwupd
    Firmware {
        /// Firmware subcommands.
        #[command(subcommand)]
        command: crate::cmd::firmware::FirmwareSubcommands
    }
}

/// Commands for kernel live patches.
#[derive(Subcommand, Debug)]
pub enum LivepatchSubcommands {
    /// Show whether the running kernel is patched, and what that fixes
    Status,
    /// Load the live patch installed for the running kernel, and keep live
    /// patches on
    Load {
        /// Do nothing if live patches were turned off (used at boot by
        /// zoi-livepatch.service)
        #[arg(long)]
        boot: bool
    },
    /// Turn live patches off until `load`
    Disable
}

/// Commands for the boot files Zoi writes.
#[derive(Subcommand, Debug)]
pub enum BootSubcommands {
    /// Regenerate the boot files: module index, DKMS modules, initramfs,
    /// unified kernel images, bootloader entries (finishes an update whose
    /// boot step failed)
    Regenerate,
    /// Make the next boot (only) start an entry: a kernel version, or a
    /// bootloader entry id
    Once {
        /// Kernel version (6.12.1-1) or entry id (zoios-6.12.1-1)
        entry: String
    },
    /// Show which kernels and snapshots start by themselves, which failed,
    /// and what starts next
    Status,
    /// Start the newest system again after it failed, from the next restart
    Again,
    /// Record that this start works (run by zoi-boot-good.service)
    #[command(hide = true)]
    Good {
        /// It neither works nor failed: it only installs updates, or ends in
        /// a rescue shell (run by zoi-boot-uncounted.service)
        #[arg(long)]
        uncounted: bool
    },
    /// Count nothing while the computer hibernates (run by systemd before and
    /// after it sleeps)
    #[command(hide = true)]
    Sleep {
        /// Before or after
        #[arg(value_parser = ["pre", "post"])]
        when: String
    }
}

/// Commands for UEFI Secure Boot.
#[derive(Subcommand, Debug)]
pub enum SecureBootSubcommands {
    /// Show the firmware's Secure Boot state, the signing key, and which
    /// boot files are signed
    Status,
    /// Sign the boot chain again: rebuild the unified kernel images and
    /// sign the bootloader's files with the machine's key
    Sign
}

/// Commands for reaching this computer through Tailscale.
#[derive(Subcommand, Debug)]
pub enum TailscaleSubcommands {
    /// Show the connection, the link to join with if one is needed, and who
    /// can reach SSH
    Status,
    /// Open SSH for every network again
    Open,
    /// Close SSH for other networks after the next login through Tailscale
    Close,
    /// Join the network and close SSH after a login through it (run by
    /// zoi-tailscale.service)
    #[command(hide = true)]
    Run
}

/// Commands for the btrfs snapshots of `/`.
#[derive(Subcommand, Debug)]
pub enum SnapshotSubcommands {
    /// List the snapshots
    #[command(alias = "ls")]
    List,
    /// Take a snapshot of / now
    Create {
        /// What the snapshot is for
        #[arg(short, long, default_value = "")]
        description: String
    },
    /// Make a snapshot the root at the next boot (the current root is
    /// kept as a new snapshot)
    Rollback {
        /// Snapshot number (default: the one the system was booted into)
        number: Option<u32>,
        /// Also when /boot has no kernel that matches the snapshot, or the
        /// replaced root cannot be put in the boot menu
        #[arg(long)]
        force: bool
    },
    /// Delete a snapshot
    #[command(alias = "rm")]
    Delete {
        /// Snapshot number
        number: u32
    },
    /// Keep a snapshot from being pruned
    Pin {
        /// Snapshot number
        number: u32
    },
    /// Let a snapshot be pruned again
    Unpin {
        /// Snapshot number
        number: u32
    },
    /// List the packages and files that changed since a snapshot
    Status {
        /// Snapshot number
        number: u32,
        /// Compare with this snapshot instead of the running system
        #[arg(long, value_name = "NUMBER")]
        to: Option<u32>
    },
    /// Show the lines that changed in files since a snapshot
    Diff {
        /// Snapshot number
        number: u32,
        /// Only these files and directories, as whole paths
        #[arg(value_name = "PATH")]
        paths: Vec<std::path::PathBuf>,
        /// Compare with this snapshot instead of the running system
        #[arg(long, value_name = "NUMBER")]
        to: Option<u32>
    },
    /// Tell that the system runs from a snapshot, if it does (run by
    /// zoi-snapshot-notice.service)
    #[command(hide = true)]
    Notice {
        /// The file to write it to, shown at login
        file: Option<std::path::PathBuf>,
        /// Show a notification on the desktop
        #[arg(long)]
        desktop: bool
    },
    /// Bring files back from a snapshot, without a rollback. Files that are
    /// not in the snapshot stay
    Restore {
        /// Snapshot number
        number: u32,
        /// The files and directories, as whole paths
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<std::path::PathBuf>
    }
}

/// Commands for building and managing `ZoiOS` distributions.
#[derive(Subcommand, Debug)]
pub enum DistroSubcommands {
    /// Build a new `ZoiOS` distribution image or install to a disk
    Build {
        /// The target device or image path (e.g. /dev/sdb)
        #[arg(short, long)]
        target: String,
        /// Path to the system configuration to use for the build
        #[arg(short, long)]
        config: String,
        /// Show the build plan without executing destructive commands
        #[arg(long)]
        dry_run: bool,
        /// Only warn when this service of the configuration cannot be
        /// enabled (can be repeated)
        #[arg(long, value_name = "UNIT")]
        optional_service: Vec<String>
    },
    /// Enter a `ZoiOS` sysroot (chroot) with automatic device mounting
    Chroot {
        /// Path to the `ZoiOS` root directory
        target: String,
        /// Command to run inside the chroot (defaults to /bin/bash)
        #[arg(short, long)]
        run: Option<String>,
        /// Show additional details
        #[arg(long, short)]
        verbose: bool
    }
}

/// The algorithms `zoi system secret hash --algorithm` accepts.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashAlgorithmArg {
    /// yescrypt (`$y$`), verifiable by PAM and libxcrypt (default)
    Yescrypt,
    /// Argon2id (`$argon2id$`), not verifiable by PAM or libxcrypt
    Argon2
}

impl From<HashAlgorithmArg> for zoi_system::secret::HashAlgorithm {
    fn from(arg: HashAlgorithmArg) -> Self {
        match arg {
            HashAlgorithmArg::Yescrypt => Self::Yescrypt,
            HashAlgorithmArg::Argon2 => Self::Argon2
        }
    }
}

/// Commands for managing secrets like password hashes and encrypted strings.
#[derive(Subcommand, Debug)]
pub enum SecretSubcommands {
    /// Generate a one-way hash of a password for use in system.lua. The
    /// password is asked for, or read from standard input
    Hash {
        /// The hash algorithm: yescrypt works for logins (PAM/libxcrypt);
        /// argon2 is for programs that check Argon2 themselves
        #[arg(
            short,
            long,
            value_enum,
            default_value_t = HashAlgorithmArg::Yescrypt
        )]
        algorithm: HashAlgorithmArg
    },
    /// Encrypt a sensitive string (like an API key) so only Zoi can decrypt
    /// it. The string is asked for, or read from standard input
    Encrypt,
    /// Decrypt a ZOISEC string (only works on the same machine where it was
    /// encrypted)
    Decrypt {
        /// The encrypted ZOISEC string
        secret: String
    },
    /// Export the `ZoiSEC` master key as a base64 string
    ExportKey,
    /// Import a `ZoiSEC` master key (base64). The key is asked for, or read
    /// from standard input
    ImportKey
}

/// Asks for a secret without showing it, twice when `repeat` is set, or
/// reads it from standard input when that is not a terminal. Never from an
/// argument: those stay in the shell's history and are shown by `ps`.
///
/// # Errors
///
/// Returns an error if nothing is given or it cannot be read.
fn read_secret(prompt: &str, repeat: bool) -> Result<String> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return secret_from(stdin.lock());
    }
    let theme = dialoguer::theme::ColorfulTheme::default();
    let mut question =
        dialoguer::Password::with_theme(&theme).with_prompt(prompt);
    if repeat {
        question = question
            .with_confirmation("Repeat it", "The two are not the same.");
    }
    Ok(question.interact()?)
}

/// The secret piped in through `input`, without the line break `echo` puts
/// after it.
///
/// # Errors
///
/// Returns an error if it is empty, not UTF-8 or cannot be read.
fn secret_from(mut input: impl Read) -> Result<String> {
    let mut secret = String::new();
    input.read_to_string(&mut secret)?;
    if secret.ends_with('\n') {
        secret.pop();
        if secret.ends_with('\r') {
            secret.pop();
        }
    }
    if secret.is_empty() {
        return Err(anyhow!("Nothing was given on standard input."));
    }
    Ok(secret)
}

/// Returns whether a subcommand is carried out by the `zoid` daemon, or
/// shows what the daemon would do or did.
///
/// These operate on the daemon's host system, never on an alternate root.
pub fn is_daemon_command(command: &SystemSubcommands) -> bool {
    matches!(
        command,
        SystemSubcommands::Apply { .. }
            | SystemSubcommands::Diff { .. }
            | SystemSubcommands::Declare(_)
            | SystemSubcommands::List
            | SystemSubcommands::Status
            | SystemSubcommands::Rollback { .. }
            | SystemSubcommands::Snapshot { .. }
            | SystemSubcommands::Pin { .. }
            | SystemSubcommands::Unpin { .. }
    )
}

/// Whether `command` changes the running system by other means than a
/// snapshot: it is refused in a booted one before it asks or looks for
/// anything.
fn changes_the_system(command: &SystemSubcommands) -> bool {
    use crate::cmd::declare::DeclareSubcommands;

    match command {
        SystemSubcommands::Apply { dry_run, .. } => !dry_run,
        SystemSubcommands::Declare(command) => {
            !matches!(command, DeclareSubcommands::Show)
        }
        SystemSubcommands::Rollback { snapshot, .. } => !snapshot,
        SystemSubcommands::Pin { .. }
        | SystemSubcommands::Unpin { .. }
        | SystemSubcommands::Snapshot {
            command: SnapshotSubcommands::Create { .. }
        } => true,
        _ => false
    }
}

/// Refuses `--root` for subcommands that go through `zoid`, and for those
/// about the computer's devices.
///
/// The daemon has no notion of an alternate root: it always applies to, and
/// reports on, the machine it runs on. Silently ignoring `--root` would make
/// `zoi --root /mnt system apply` reconfigure the host instead of `/mnt`.
///
/// # Errors
///
/// Returns an error if `sysroot` is set and `command` is one of these.
pub fn check_root_supported(
    command: &SystemSubcommands,
    sysroot: Option<&std::path::Path>
) -> Result<()> {
    if let Some(root) = sysroot
        && is_daemon_command(command)
    {
        return Err(anyhow!(
            "'--root {}' is not supported for this command: it is about the \
             running system, which the zoid daemon manages. Use 'zoi system \
             distro build' or 'zoi system distro chroot' to work with another \
             root.",
            root.display()
        ));
    }
    if let Some(root) = sysroot
        && matches!(command, SystemSubcommands::Firmware { .. })
    {
        return Err(anyhow!(
            "'--root {}' is not supported for this command: firmware belongs \
             to the devices of the running computer.",
            root.display()
        ));
    }
    Ok(())
}

/// Run the system management command.
///
/// # Errors
///
/// Returns an error if:
/// - The command is not run on `ZoiOS` (except for secrets, distro and firmware
///   commands).
/// - Package validation fails during a distro build.
/// - The user aborts a build.
/// - Any OS management daemon request fails.
/// # Errors
///
/// Returns an error if the system operation fails.
pub fn run(args: SystemCommand, yes: bool) -> Result<()> {
    check_root_supported(
        &args.command,
        zoi_core::sysroot::get_sysroot().as_deref()
    )?;

    let is_secret = matches!(args.command, SystemSubcommands::Secret { .. });
    let is_distro = matches!(args.command, SystemSubcommands::Distro { .. });
    // fwupd is the same everywhere.
    let is_firmware =
        matches!(args.command, SystemSubcommands::Firmware { .. });

    if !is_secret && !is_distro && !is_firmware && !is_zoios() {
        return Err(anyhow!(
            "OS management features are only available on ZoiOS systems."
        ));
    }
    if changes_the_system(&args.command) {
        zoi_system::snapshot::refuse_in_snapshot()?;
    }

    match args.command {
        SystemSubcommands::Declare(command) => {
            #[cfg(unix)]
            crate::cmd::declare::run_system(command)?;
            #[cfg(not(unix))]
            {
                let _ = command;
                return Err(anyhow!(
                    "OS management daemon commands are only supported on Unix."
                ));
            }
        }
        SystemSubcommands::Secret { command } => match command {
            SecretSubcommands::Hash { algorithm } => {
                let password = read_secret("Password", true)?;
                let hash = zoi_system::secret::hash_password_with(
                    &password,
                    algorithm.into()
                )?;
                if algorithm == HashAlgorithmArg::Argon2 {
                    println!("Password hash generated successfully:");
                    println!("\n  {}\n", hash.green());
                    println!(
                        "{} Logins cannot use an Argon2 hash: PAM checks \
                         passwords with libxcrypt, which has no Argon2. For a \
                         user password in system.lua, use the default \
                         (yescrypt).",
                        "Note:".yellow().bold()
                    );
                } else {
                    println!(
                        "Password hash generated successfully. Use this in \
                         your system.lua:"
                    );
                    println!("\n  {}", hash.green());
                }
            }
            SecretSubcommands::Encrypt => {
                let value = read_secret("Value to encrypt", false)?;
                let encrypted = zoi_system::secret::encrypt_secret(&value)?;
                println!(
                    "Value encrypted successfully. Use this in your \
                     system.lua or home.lua:"
                );
                println!("\n  {}", encrypted.yellow());
                println!(
                    "\n{}",
                    "Note: This can only be decrypted by Zoi on this specific \
                     machine."
                        .dimmed()
                );
            }
            SecretSubcommands::Decrypt { secret } => {
                let decrypted = zoi_system::secret::decrypt_secret(&secret)?;
                if decrypted == secret {
                    return Err(anyhow!(
                        "Input is not a valid Zoi secret string."
                    ));
                }
                println!("Secret decrypted successfully:");
                println!("\n  {}", decrypted.green());
            }
            SecretSubcommands::ExportKey => {
                let key = zoi_system::secret::export_master_key()?;
                println!("ZoiSEC Master Key (base64):");
                println!("\n  {}", key.yellow());
                println!(
                    "\n{}",
                    "Keep this key safe! Anyone with this key can decrypt \
                     your ZoiSEC secrets."
                        .red()
                        .bold()
                );
            }
            SecretSubcommands::ImportKey => {
                let key = read_secret("Master key (base64)", false)?;
                zoi_system::secret::import_master_key(key.trim())?;
                println!(
                    "{} ZoiSEC master key imported successfully.",
                    "Success:".green()
                );
            }
        },
        SystemSubcommands::Distro { command } => match command {
            DistroSubcommands::Build {
                target,
                config,
                dry_run,
                optional_service
            } => {
                let target_path = std::path::Path::new(&target);
                let config = load_system_lua(&config)?;

                // Pre-flight: Validate packages exist in registry
                println!(
                    "{} Validating {} packages...",
                    "::".bold().blue(),
                    config.packages.len().to_string().cyan()
                );
                for pkg_id in &config.packages {
                    if let Err(e) = zoi_resolver::resolve::resolve_source(
                        pkg_id, None, true, true
                    ) {
                        return Err(anyhow!(
                            "Package validation failed for '{pkg_id}': {e}"
                        ));
                    }
                }

                print_build_summary(&target, &config, dry_run);
                crate::cmd::system_check::print(
                    &zoi_system::check::check_alone(&config)
                );

                if !dry_run
                    && !zoi_core::utils::ask_for_confirmation(
                        "Are you sure you want to proceed with the build? \
                         This will install ZoiOS to the target device.",
                        yes
                    )
                {
                    return Err(anyhow!("Build aborted by user."));
                }

                println!(
                    "{} Orchestrating ZoiOS build on {}...",
                    "::".bold().blue(),
                    target.cyan()
                );

                // Marker
                zoi_system::distro::initialize_zoios_marker(
                    target_path,
                    dry_run
                )?;
                // The target's own system.lua, read by the kernel pipeline
                // while the packages install (kernel parameters, bootloader)
                // and by `zoi system apply` once it runs.
                zoi_system::distro::install_system_lua(
                    target_path,
                    &config,
                    dry_run
                )?;

                // Install packages into target sysroot
                let before = transaction_ids();
                if dry_run {
                    println!(
                        "  {} Would install base packages: {}",
                        "[DRY-RUN]".dimmed(),
                        config.packages.join(", ")
                    );
                } else {
                    println!(
                        "{} Installing base packages to {}...",
                        "::".bold().blue(),
                        target.cyan()
                    );

                    seed_target_registries()?;
                    // Builtin keys are written once at startup, before the
                    // sysroot pointed at the target, so the target's keyring
                    // is still empty and archive signatures would not verify.
                    crate::pkg::pgp::ensure_builtin_keys()?;
                }
                // The packages' hooks run once, after the settings below
                // are written too: the initramfs hook, say, copies the
                // console keymap and locale they write.
                let hooks =
                    (!dry_run).then(crate::cmd::post_transaction::Batch::open);
                if !dry_run {
                    install_system_packages(&config, yes)?;
                }
                let transactions = new_transactions(&before);

                // Accounts, settings (hostname, time zone, locales,
                // keyboard, networking, fstab) and the services they and
                // services({...}) name, written into the target, never the
                // host (a dry run reads only the target too). Done before
                // the generation is finalised so a failure aborts the build
                // with the target still in a state the administrator can
                // inspect and retry.
                println!(
                    "{} Applying accounts and system settings...",
                    "::".bold().blue()
                );
                let settings_root = std::fs::canonicalize(target_path)
                    .unwrap_or_else(|_| target_path.to_path_buf());
                let mut outcome = zoi_system::apply::apply_configuration(
                    &settings_root,
                    &config,
                    dry_run
                );
                outcome.excuse_services(&optional_service);
                outcome.print();
                if let Some(hooks) = hooks {
                    let mut problems = rerun_hooks_for_settings(
                        &hooks,
                        &settings_root,
                        &outcome.settings.changed
                    );
                    problems.extend(hooks.finish());
                    if !problems.is_empty() {
                        return Err(crate::cmd::post_transaction::failure(
                            "The packages were installed",
                            &problems
                        ));
                    }
                    // A system without a declared hostname still gets one,
                    // unless a package provided it.
                    let hostname = settings_root.join("etc/hostname");
                    if config.system.hostname.is_none() && !hostname.exists() {
                        std::fs::write(&hostname, "zoios\n")?;
                    }
                }
                let problems = outcome.problems();
                if !problems.is_empty() {
                    return Err(anyhow!(
                        "Failed to configure the target:\n  {}",
                        problems.join("\n  ")
                    ));
                }

                zoi_system::distro::finalize_zoios_marker(
                    target_path,
                    dry_run
                )?;

                // Finalize Generation
                zoi_system::distro::finalize_first_generation(
                    target_path,
                    &config,
                    transactions,
                    dry_run
                )?;

                let success_msg = if dry_run {
                    "Dry-run complete"
                } else {
                    "ZoiOS build complete"
                };
                println!(
                    "{} {} on {}.",
                    "Success:".green(),
                    success_msg,
                    target.cyan()
                );
            }
            DistroSubcommands::Chroot {
                target,
                run,
                verbose
            } => {
                let target_path = std::path::Path::new(&target);
                if !target_path.exists() {
                    return Err(anyhow!(
                        "Target path '{target}' does not exist."
                    ));
                }

                let os_release = target_path.join("etc/os-release");
                if !os_release.exists() {
                    return Err(anyhow!(
                        "Target path '{target}' is not a valid ZoiOS root \
                         (missing /etc/os-release)."
                    ));
                }

                // --- BOOTSTRAP AUDIT ---

                // Filesystem check
                let fs_type = std::process::Command::new("stat")
                    .arg("-f")
                    .arg("-c")
                    .arg("%T")
                    .arg(&target)
                    .output();
                if let Ok(out) = fs_type {
                    let t =
                        String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if t == "msdos" || t == "vfat" {
                        eprintln!(
                            "\n{} CRITICAL: Target filesystem is '{}'. ZoiOS \
                             requires a Linux filesystem (ext4, btrfs, xfs) \
                             to support hard links and permissions. Your \
                             bootstrap will NOT work on FAT32.",
                            "Error:".red().bold(),
                            t.yellow()
                        );
                    } else if verbose {
                        println!(
                            "{} Filesystem type: {}",
                            "::".bold().blue(),
                            t.green()
                        );
                    }
                }

                // Merged-Usr Symlink Audit
                let mut broken_layout = false;
                for sym in &["bin", "sbin", "lib", "lib64"] {
                    let p = target_path.join(sym);
                    let meta = std::fs::symlink_metadata(&p);
                    if let Ok(m) = meta {
                        if !m.file_type().is_symlink() {
                            eprintln!(
                                "{} WARNING: '/{}' is a real directory, but \
                                 ZoiOS expects a merged-usr symlink to \
                                 'usr/{}'.",
                                "::".bold().yellow(),
                                sym,
                                sym
                            );
                            broken_layout = true;
                        } else if let Ok(target) = std::fs::read_link(&p) {
                            if target.is_absolute() {
                                eprintln!(
                                    "{} WARNING: '/{}' is an absolute symlink \
                                     to '{}'. This WILL break inside the \
                                     chroot. It should be relative (e.g. \
                                     'usr/{}').",
                                    "::".bold().yellow(),
                                    sym,
                                    target.display(),
                                    sym
                                );
                                broken_layout = true;
                            } else {
                                let abs_target = target_path.join(target);
                                if !abs_target.exists() {
                                    eprintln!(
                                        "{} WARNING: Symlink '/{}' points to \
                                         non-existent path '{}'.",
                                        "::".bold().yellow(),
                                        sym,
                                        abs_target.display()
                                    );
                                    broken_layout = true;
                                }
                            }
                        }
                    } else if *sym != "sbin" {
                        eprintln!(
                            "{} WARNING: '/{}' is missing! Your binaries will \
                             likely fail to find their loader or shell.",
                            "::".bold().yellow(),
                            sym
                        );
                        broken_layout = true;
                    }
                }

                // Dynamic Loader Validation (The common cause of 139)
                let mut loader_found = false;
                let loaders = [
                    "usr/lib/ld-linux-x86-64.so.2",
                    "lib64/ld-linux-x86-64.so.2",
                    "lib/ld-linux-x86-64.so.2"
                ];
                for l in &loaders {
                    let lp = target_path.join(l);
                    if lp.exists() {
                        loader_found = true;
                        if let Ok(mut file) = std::fs::File::open(&lp) {
                            let mut magic = [0u8; 4];
                            if file.read_exact(&mut magic).is_ok() {
                                if magic != [0x7f, b'E', b'L', b'F'] {
                                    eprintln!(
                                        "{} CRITICAL: Dynamic loader '{}' is \
                                         NOT an ELF file! Your glibc \
                                         installation is corrupted.",
                                        "Error:".red().bold(),
                                        l
                                    );
                                }
                            } else {
                                eprintln!(
                                    "{} CRITICAL: Dynamic loader '{}' is 0 \
                                     bytes or unreadable.",
                                    "Error:".red().bold(),
                                    l
                                );
                            }
                        }
                        break;
                    }
                }
                if !loader_found {
                    eprintln!(
                        "{} Dynamic loader not found. Binaries WILL Segfault \
                         (139).",
                        "::".bold().yellow()
                    );
                }

                if broken_layout || !loader_found {
                    println!(
                        "{} Hint: Your ZoiOS bootstrap appears incomplete or \
                         corrupted. Please verify your base system packages.",
                        "::".bold().blue()
                    );
                }

                if verbose {
                    println!(
                        "{} Entering sysroot at {}...",
                        "::".bold().blue(),
                        target.cyan()
                    );
                }

                let mut envs = std::collections::HashMap::new();
                envs.insert(
                    "PATH".to_string(),
                    "/usr/bin:/bin:/usr/sbin:/sbin".to_string()
                );
                envs.insert("SHELL".to_string(), "/usr/bin/bash".to_string());
                envs.insert(
                    "TERM".to_string(),
                    std::env::var("TERM")
                        .unwrap_or_else(|_| "xterm-256color".to_string())
                );

                // Resolve shell path in guest (Prefer /usr/bin/bash)
                let mut shell_bin = std::path::PathBuf::from("/usr/bin/bash");
                if !target_path.join("usr/bin/bash").exists()
                    && target_path.join("bin/bash").exists()
                {
                    shell_bin = std::path::PathBuf::from("/bin/bash");
                }

                if verbose {
                    let cmd_display = if let Some(r) = &run {
                        format!("{} -c '{}'", shell_bin.display(), r)
                    } else {
                        shell_bin.display().to_string()
                    };
                    println!(
                        "{} Running inside chroot: {}",
                        "::".bold().blue(),
                        cmd_display.green()
                    );
                }

                #[cfg(target_os = "linux")]
                {
                    // Name resolution inside the chroot uses the host's
                    // resolver settings (as arch-chroot does): the target's
                    // own `/etc/resolv.conf` is filled in by a network
                    // service at boot, which never runs in a chroot. A copy
                    // is mounted, so nothing in the chroot can change the
                    // host's file.
                    let resolv = host_resolv_conf_copy(target_path);
                    let binds: Vec<(std::path::PathBuf, std::path::PathBuf)> =
                        resolv
                            .as_ref()
                            .map(|(file, guest)| {
                                vec![(file.path().to_path_buf(), guest.clone())]
                            })
                            .unwrap_or_default();
                    let mut cmd = if let Some(run_cmd) = run {
                        let args = vec!["-c".to_string(), run_cmd];
                        crate::sandbox::wrap_command_in_root(
                            target_path,
                            &shell_bin,
                            &args,
                            &envs,
                            &binds,
                            false
                        )?
                    } else {
                        // An interactive shell keeps the terminal, so it has
                        // job control.
                        crate::sandbox::wrap_interactive_command_in_root(
                            target_path,
                            &shell_bin,
                            &[],
                            &envs,
                            &binds
                        )?
                    };

                    if verbose {
                        println!(
                            "{} Full command: {:?}",
                            "::".bold().blue(),
                            cmd
                        );
                    }

                    let status = cmd.status()?;
                    if !status.success() {
                        let code = status.code().unwrap_or(1);
                        eprintln!(
                            "\n{} Chroot execution failed with exit code: {}",
                            "Error:".red().bold(),
                            code.to_string().yellow()
                        );
                        if code == 139 {
                            println!(
                                "{} Hint: Segfaults (139) often indicate an \
                                 instruction set mismatch (e.g. x86-64-v3 \
                                 binaries on older CPUs).",
                                "::".bold().blue()
                            );
                        }
                        std::process::exit(code);
                    }
                }

                #[cfg(not(target_os = "linux"))]
                return Err(anyhow!(
                    "Distro chroot is only supported on Linux via Bubblewrap."
                ));
            }
        },
        SystemSubcommands::SecureBoot { command } => match command {
            SecureBootSubcommands::Status => print_secure_boot_status(),
            SecureBootSubcommands::Sign => {
                if !zoi_core::utils::is_effective_root() {
                    return Err(anyhow!("signing the boot chain needs root"));
                }
                let _lock = crate::cmd::kernel::boot_lock()?;
                let root = zoi_system::kernel::system_root();
                let report = zoi_system::kernel::resign_all_in(&root)?;
                report.print();
                if !report.errors.is_empty() {
                    return Err(anyhow!(
                        "{} step(s) failed: the boot chain may not boot under \
                         Secure Boot",
                        report.errors.len()
                    ));
                }
                println!("{} The boot chain is signed.", "Success:".green());
            }
        },
        SystemSubcommands::Tailscale { command } => run_tailscale(&command)?,
        SystemSubcommands::Boot { command } => run_boot(command)?,
        SystemSubcommands::Repair { dry_run } => {
            crate::cmd::repair::run(dry_run, yes)?;
        }
        SystemSubcommands::Kernel { command } => {
            crate::cmd::kernel::run(&command)?;
        }
        SystemSubcommands::Livepatch { command } => run_livepatch(&command)?,
        SystemSubcommands::Firmware { command } => {
            crate::cmd::firmware::run(&command, yes)?;
        }
        SystemSubcommands::Apply {
            file,
            anyway,
            dry_run
        } => {
            if dry_run {
                let mut config = load_system_lua(&file)?;
                config.anyway = anyway;
                return crate::cmd::system_plan::dry_run(&config);
            }
            println!("Reading system configuration from {}...", file.cyan());
            let mut config = load_system_lua(&file)?;
            config.anyway = anyway;
            crate::cmd::system_check::confirm(
                &mut config,
                "Correct it, or add --anyway to apply it even so."
            )?;
            #[cfg(unix)]
            {
                config.run = Some(run_options());
                let response =
                    send_request(Request::ApplySystemConfig(Box::new(config)))?;
                handle_response(response)?;
            }
            #[cfg(not(unix))]
            {
                let _ = config;
                return Err(anyhow!(
                    "OS management daemon commands are only supported on Unix."
                ));
            }
        }
        SystemSubcommands::Diff { generation } => {
            crate::cmd::system_plan::diff(generation)?;
        }
        #[cfg(unix)]
        SystemSubcommands::List => {
            let response = send_request(Request::ListGenerations)?;
            match response {
                Response::Generations(gens) => {
                    print!("{}", format_generations(&gens));
                }
                _ => handle_response(response)?
            }
        }
        #[cfg(unix)]
        SystemSubcommands::Status => {
            let response = send_request(Request::GetStatus)?;
            handle_response(response)?;
        }
        #[cfg(not(unix))]
        SystemSubcommands::List | SystemSubcommands::Status => {
            return Err(anyhow!(
                "OS management daemon commands are only supported on Unix."
            ));
        }
        SystemSubcommands::Rollback { id, snapshot } => {
            #[cfg(unix)]
            {
                println!(
                    "Rolling back to generation {}{}...",
                    id.to_string().yellow(),
                    if snapshot { " from its snapshot" } else { "" }
                );
                let request = if snapshot {
                    Request::RollbackGenerationSnapshot(id)
                } else {
                    Request::RollbackGeneration(id)
                };
                handle_response(send_request(request)?)?;
            }
            #[cfg(not(unix))]
            let _ = (id, snapshot);
            #[cfg(not(unix))]
            return Err(anyhow!(
                "OS management daemon commands are only supported on Unix."
            ));
        }
        SystemSubcommands::Snapshot { command } => {
            #[cfg(unix)]
            run_snapshot_command(command, yes)?;
            #[cfg(not(unix))]
            {
                let _ = command;
                return Err(anyhow!(
                    "OS management daemon commands are only supported on Unix."
                ));
            }
        }
        SystemSubcommands::Pin { id } => {
            #[cfg(unix)]
            {
                let response = send_request(Request::PinGeneration(id, true))?;
                handle_response(response)?;
            }
            #[cfg(not(unix))]
            let _ = id;
            #[cfg(not(unix))]
            return Err(anyhow!(
                "OS management daemon commands are only supported on Unix."
            ));
        }
        SystemSubcommands::Unpin { id } => {
            #[cfg(unix)]
            {
                let response = send_request(Request::PinGeneration(id, false))?;
                handle_response(response)?;
            }
            #[cfg(not(unix))]
            let _ = id;
            #[cfg(not(unix))]
            return Err(anyhow!(
                "OS management daemon commands are only supported on Unix."
            ));
        }
    }

    Ok(())
}

/// The options this command was given, for the daemon to install packages with.
#[cfg(unix)]
pub(crate) fn run_options() -> zoi_system::config::RunOptions {
    let solver = crate::pkg::install::pubgrub::solver_options();
    zoi_system::config::RunOptions {
        offline: zoi_core::offline::is_offline(),
        overwrite: zoi_core::overwrite::patterns(),
        accept_advisories: zoi_core::advisories::accepted(),
        choose: solver.choose,
        with: solver.with,
        no_recommends: solver.no_recommends
    }
}

/// Installs `config`'s `packages({...})` in system scope, with the options
/// table entries carry (`version`, `options`, `optionals`,
/// `sub_packages`, ...). Packages already installed are skipped; see
/// [`reconcile_installed_versions`] for the ones at another version.
///
/// # Errors
///
/// Returns an error if the install fails (it is then rolled back).
pub fn install_system_packages(
    config: &zoi_system::config::SystemConfig,
    yes: bool
) -> Result<()> {
    // Building a distribution does not hold it yet, and another Zoi would take
    // this transaction for an interrupted one.
    let _lock = crate::pkg::lock::acquire_lock()?;
    if config.packages.is_empty() {
        return Ok(());
    }
    crate::cmd::install::run(
        &config.packages,
        None,
        false, // force
        false, // all_optional
        yes,
        Some(crate::cli::InstallScope::System),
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
        false,
        Some(system_project(config))
    )
    .map(|_| ())
}

/// `config`'s `packages({...})` as a project, which carries the options of
/// table entries to the install.
pub(crate) fn system_project(
    config: &zoi_system::config::SystemConfig
) -> zoi_project::config::ProjectConfig {
    zoi_project::config::ProjectConfig {
        name: "system".to_string(),
        registries: std::collections::HashMap::new(),
        packages: Vec::new(),
        pkgs: config.packages.clone(),
        pkgs_v2: config.packages_v2.clone(),
        config: zoi_project::config::ProjectLocalConfig::default(),
        commands: Vec::new(),
        environments: Vec::new(),
        shell: Some(zoi_project::config::ShellSpec::default()),
        imports: std::collections::BTreeMap::default(),
        package_export: None
    }
}

/// The package among `installed` that the entry `spec` of `packages({...})`
/// asks for in `scope`, whatever its version.
pub(crate) fn installed_for<'a>(
    spec: &str,
    installed: &'a [zoi_core::types::InstallManifest],
    scope: zoi_core::types::Scope
) -> Option<&'a zoi_core::types::InstallManifest> {
    let request = zoi_resolver::resolve::PackageRequest {
        version_spec: None,
        ..zoi_resolver::resolve::parse_source_string(spec).ok()?
    };
    let there = installed.iter().filter(|m| m.scope == scope);
    asked_for(&request, there).first().copied()
}

/// The version the entry `spec` of `packages({...})` resolves to when it is
/// not that of the installed package `current`, and whether it is newer.
///
/// # Errors
///
/// Returns an error if `spec` cannot be resolved.
pub(crate) fn compare_build(
    spec: &str,
    current: &zoi_core::types::InstallManifest,
    yes: bool
) -> Result<Option<(bool, String)>> {
    use zoi_core::version::{FullVersion, display_version, is_newer};

    let (pkg, version, ..) =
        zoi_resolver::resolve::resolve_package_and_version(
            spec,
            Some(current.scope),
            true,
            yes
        )?;
    let wanted = FullVersion::new(pkg.epoch, &version, &pkg.revision);
    let have =
        FullVersion::new(current.epoch, &current.version, &current.revision);
    Ok((wanted != have).then(|| {
        (
            is_newer(have, wanted),
            display_version(pkg.epoch, &version, &pkg.revision)
        )
    }))
}

/// Brings `config`'s packages that are installed at a different version
/// than the one their entry resolves to (a newer registry version, or a
/// changed `version`) to that version with `zoi update`.
///
/// Zoi does not downgrade: an installed build newer than the one asked for
/// is reported as a warning. Returns `(warnings, errors)`.
pub fn reconcile_installed_versions(
    config: &zoi_system::config::SystemConfig,
    yes: bool
) -> (Vec<String>, Vec<String>) {
    use zoi_core::types::Scope;

    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    for spec in &config.packages {
        let Some(current) = installed_for(spec, &installed, Scope::System)
        else {
            continue;
        };
        match compare_build(spec, current, yes) {
            Ok(None) => {}
            Ok(Some((true, _))) => {
                if let Err(e) = crate::cmd::update::run_scoped(
                    Some(Scope::System),
                    false,
                    std::slice::from_ref(spec),
                    yes,
                    false,
                    false,
                    false,
                    false,
                    false
                ) {
                    errors.push(format!("Failed to update {spec}: {e:#}"));
                }
            }
            Ok(Some((false, wanted))) => warnings.push(format!(
                "{spec}: {} is installed, newer than the {wanted} system.lua \
                 resolves to; Zoi does not downgrade it (roll back, or \
                 uninstall it, and apply again)",
                current.version
            )),
            Err(e) => warnings.push(format!(
                "could not check {spec} for a newer version: {e}"
            ))
        }
    }
    (warnings, errors)
}

/// The explicitly installed system packages that `config` does not request;
/// applying it removes them.
///
/// Packages installed as dependencies are never returned: they belong to
/// whatever requested them, and removing them here would break a package the
/// configuration still wants.
#[must_use]
pub fn undeclared_system_packages(
    config: &zoi_system::config::SystemConfig
) -> Vec<zoi_core::types::InstallManifest> {
    use zoi_core::types::{InstallReason, Scope};

    let Ok(installed) = zoi_resolver::local::get_installed_packages() else {
        return Vec::new();
    };

    let requests: Vec<_> = config
        .packages
        .iter()
        .filter_map(|spec| {
            zoi_resolver::resolve::parse_source_string(spec).ok()
        })
        .collect();

    let system = installed.iter().filter(|m| m.scope == Scope::System);
    let listed: Vec<_> = requests
        .iter()
        .flat_map(|request| asked_for(request, system.clone()))
        .collect();
    system
        .filter(|m| matches!(m.reason, InstallReason::Direct))
        .filter(|m| !listed.iter().any(|listed| same_package(listed, m)))
        .cloned()
        .collect()
}

/// Removes the packages `config` does not list (see
/// [`undeclared_system_packages`]), each as a transaction of its own, those
/// that need others first. One that a package which stays still needs is
/// kept, and becomes a dependency: it goes once nothing needs it.
///
/// Returns what failed.
#[must_use]
pub fn remove_undeclared_packages(
    config: &zoi_system::config::SystemConfig
) -> Vec<String> {
    remove_packages(undeclared_system_packages(config))
        .into_iter()
        .map(|(source, e)| {
            format!(
                "Failed to remove {source}, which system.lua no longer lists: \
                 {e:#}"
            )
        })
        .collect()
}

/// Takes the packages out of `going` that one of `installed` which stays
/// needs. Returns each with a package that needs it.
pub(crate) fn keep_needed(
    installed: &Installed,
    going: &mut Vec<zoi_core::types::InstallManifest>
) -> Vec<(
    zoi_core::types::InstallManifest,
    zoi_core::types::InstallManifest
)> {
    let mut kept = Vec::new();
    // Keeping one can mean that another it needs has to stay as well.
    while let Some((index, needed_by)) =
        going.iter().enumerate().find_map(|(index, manifest)| {
            let needed_by = installed.needed_by(manifest, going.as_slice());
            needed_by.first().cloned().map(|first| (index, first))
        })
    {
        kept.push((going.remove(index), needed_by));
    }
    kept
}

/// Takes the packages out of `going` that the system cannot do without.
/// Returns each with the reason.
pub(crate) fn keep_protected(
    installed: &Installed,
    going: &mut Vec<zoi_core::types::InstallManifest>
) -> Vec<(
    zoi_core::types::InstallManifest,
    zoi_uninstall::protected::Why
)> {
    let mut kept = Vec::new();
    going.retain(|manifest| {
        let why = installed.protection().why(manifest);
        kept.extend(why.map(|why| (manifest.clone(), why)));
        why.is_none()
    });
    kept
}

/// Removes `packages`, which a configuration no longer lists, as
/// [`remove_undeclared_packages`] describes. Returns the source and error
/// of each that failed.
pub(crate) fn remove_packages(
    mut packages: Vec<zoi_core::types::InstallManifest>
) -> Vec<(String, anyhow::Error)> {
    if packages.is_empty() {
        return Vec::new();
    }
    let installed = match zoi_resolver::local::get_installed_packages()
        .and_then(Installed::new)
    {
        Ok(installed) => installed,
        Err(e) => return vec![("packages".to_string(), e)]
    };
    let mut failed = Vec::new();
    for (manifest, why) in keep_protected(&installed, &mut packages) {
        println!("Keeping {}: {why}.", unversioned_manifest_source(&manifest));
    }
    for (manifest, needed_by) in keep_needed(&installed, &mut packages) {
        let source = unversioned_manifest_source(&manifest);
        let parent = zoi_resolver::local::installed_manifest_source(&needed_by);
        println!("Keeping {source}, which {parent} needs, as a dependency.");
        let reason = zoi_core::types::InstallReason::Dependency { parent };
        if let Err(e) = crate::cmd::mark::set_reason(&manifest, &reason) {
            failed.push((source, e));
        }
    }

    for manifest in installed.removal_order(packages) {
        // Without the version: with it, an older stored build would be
        // activated instead.
        let source = unversioned_manifest_source(&manifest);
        println!("Removing package no longer in configuration: {source}...");
        if let Err(e) = crate::cmd::uninstall::run(
            std::slice::from_ref(&source),
            Some(match manifest.scope {
                zoi_core::types::Scope::User => crate::cli::InstallScope::User,
                zoi_core::types::Scope::System => {
                    crate::cli::InstallScope::System
                }
                zoi_core::types::Scope::Project => {
                    crate::cli::InstallScope::Project
                }
            }),
            false,
            false,
            false,
            true,
            crate::cmd::uninstall::args::cleans_requirements(),
            None,
            false,
            false,
            false
        ) {
            failed.push((source, e));
        }
    }
    failed
}

/// The ids of every recorded package transaction (unfinished and
/// committed).
#[must_use]
pub fn transaction_ids() -> std::collections::BTreeSet<String> {
    zoi_transaction::ids()
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// The transactions recorded since `before` was taken with
/// [`transaction_ids`], oldest first (ids are UUID v7, which sort by
/// time).
#[must_use]
pub fn new_transactions(
    before: &std::collections::BTreeSet<String>
) -> Vec<String> {
    transaction_ids()
        .into_iter()
        .filter(|id| !before.contains(id))
        .collect()
}

/// `zoi system boot`: regenerates the boot files, sets a one-shot boot entry,
/// or tells and changes what starts, for the running system (or `--root`).
///
/// # Errors
///
/// Returns an error if a change is not made as root, or the boot files could
/// not all be written.
fn run_boot(command: BootSubcommands) -> Result<()> {
    if matches!(command, BootSubcommands::Status) {
        return print_boot_status(&zoi_system::kernel::system_root());
    }
    if !zoi_core::utils::is_effective_root() {
        return Err(anyhow!("changing the boot files needs root"));
    }
    // `good` runs at every start, where it must not wait or fail: the boot
    // files are only tidied up when nobody else changes them. `again` is for a
    // system that runs from a snapshot, too, and nothing holds up `sleep`.
    let lock = match command {
        BootSubcommands::Good { .. } if !zoi_core::lock::is_held() => {
            crate::cmd::kernel::boot_lock().ok()
        }
        BootSubcommands::Good { .. }
        | BootSubcommands::Sleep { .. }
        | BootSubcommands::Again => None,
        _ => Some(crate::cmd::kernel::boot_lock()?)
    };
    let root = zoi_system::kernel::system_root();
    let boot = zoi_system::kernel::configured_boot(&root);
    match command {
        BootSubcommands::Regenerate => {
            let report = zoi_system::kernel::rebuild_all_in(&root, &boot)?;
            report.print();
            if !report.errors.is_empty() {
                return Err(anyhow!(
                    "{} step(s) failed: the system may not boot its kernels",
                    report.errors.len()
                ));
            }
            if let Ok(manager) = zoi_system::snapshot::SnapshotManager::detect(
                &zoi_system::snapshot::SystemRunner
            ) {
                manager.boot_files_written()?;
            }
            println!(
                "{} The boot files are up to date{}.",
                "Success:".green(),
                report
                    .bootloader
                    .as_deref()
                    .map(|b| format!(" ({b})"))
                    .unwrap_or_default()
            );
        }
        BootSubcommands::Once { entry } => {
            let done = zoi_system::boot::boot_once(
                &root,
                boot.bootloader.as_ref(),
                &entry
            )?;
            println!("{} {done}", "Success:".green());
        }
        BootSubcommands::Status => {}
        BootSubcommands::Again => {
            zoi_system::steps::try_again(&root)?;
            println!(
                "{} The newest system starts again at the next restart.",
                "Success:".green()
            );
        }
        BootSubcommands::Sleep { when } => {
            zoi_system::steps::sleep(&root, when == "pre")?;
        }
        BootSubcommands::Good { uncounted: true } => {
            zoi_system::steps::uncounted(&root)?;
        }
        BootSubcommands::Good { uncounted: false } => {
            for note in zoi_system::steps::started_well(&root, lock.is_some())?
            {
                eprintln!("{} {note}", "Warning:".yellow());
            }
        }
    }
    Ok(())
}

/// `zoi system tailscale`: who can reach SSH on the running system.
///
/// # Errors
///
/// Returns an error if it is not run as root, or the firewall or Tailscale
/// refuse it.
fn run_tailscale(command: &TailscaleSubcommands) -> Result<()> {
    use zoi_system::tailscale::{
        Installed, close_after_login, open, run, status
    };

    if !zoi_core::utils::is_effective_root() {
        return Err(anyhow!("`zoi system tailscale` needs root"));
    }
    let root = std::path::Path::new("/");
    if zoi_system::kernel::system_root() != root {
        return Err(anyhow!(
            "--root is not supported for this command: it is about the \
             running system"
        ));
    }
    match command {
        TailscaleSubcommands::Status => {
            for line in status(&Installed, root)? {
                println!("{line}");
            }
        }
        TailscaleSubcommands::Open => {
            open(&Installed, root)?;
            println!(
                "SSH is open for every network, until `zoi system tailscale \
                 close`."
            );
        }
        TailscaleSubcommands::Close => {
            close_after_login(&Installed, root)?;
            println!(
                "SSH closes for other networks when somebody is logged in \
                 through Tailscale. See `zoi system tailscale status`."
            );
        }
        TailscaleSubcommands::Run => run()?
    }
    Ok(())
}

/// `zoi system livepatch`: shows, loads or turns off kernel live patches.
///
/// # Errors
///
/// Returns an error if a change is not made as root, or the kernel refuses
/// it.
#[cfg(target_os = "linux")]
fn run_livepatch(command: &LivepatchSubcommands) -> Result<()> {
    use zoi_system::livepatch::{Outcome, disable, load, status};

    // Live patches belong to the kernel that is running, whatever `--root`
    // says.
    let root = std::path::Path::new("/");
    if !matches!(command, LivepatchSubcommands::Status)
        && !zoi_core::utils::is_effective_root()
    {
        return Err(anyhow!("changing live patches needs root"));
    }
    match command {
        LivepatchSubcommands::Status => print_livepatch_status(&status(root)?),
        LivepatchSubcommands::Load { boot } => {
            let outcome = load(root, *boot)?;
            outcome.print();
            if *boot || outcome.message().is_some() {
                return Ok(());
            }
            println!(
                "{}",
                if matches!(outcome, Outcome::AlreadyActive(_)) {
                    "The live patch is already in use."
                } else {
                    "No live patch is installed for the running kernel."
                }
            );
        }
        LivepatchSubcommands::Disable => {
            let modules = disable(root)?;
            println!(
                "{} Live patches are off until 'zoi system livepatch load'{}.",
                "Success:".green(),
                if modules.is_empty() {
                    String::new()
                } else {
                    format!(" (was using {})", modules.join(", "))
                }
            );
        }
    }
    Ok(())
}

/// Live patches exist on Linux only.
///
/// # Errors
///
/// Always returns an error.
#[cfg(not(target_os = "linux"))]
fn run_livepatch(_command: &LivepatchSubcommands) -> Result<()> {
    Err(anyhow!("live patches are only available on Linux"))
}

/// Prints what `zoi system livepatch status` shows.
#[cfg(target_os = "linux")]
fn print_livepatch_status(status: &zoi_system::livepatch::Status) {
    let line = |label: &str, value: &str| {
        println!("{:<13}{value}", format!("{label}:").bold());
    };
    let list = |label: &str, fixes: &[zoi_system::livepatch::Fix]| {
        if fixes.is_empty() {
            return;
        }
        println!("{}", format!("{label}:").bold());
        for fix in fixes {
            println!("  {}  {}", fix.id, fix.summary);
        }
    };
    line("Kernel", &status.kernel);
    line("Build ID", status.build_id.as_deref().unwrap_or("unknown"));
    let transition = status.loaded.iter().any(|l| l.transition);
    let module = status.available.as_ref().and_then(|d| d.module.as_ref());
    let state = if !status.supported {
        "not supported by this kernel"
    } else if transition {
        "switching over"
    } else if status.active() {
        "patched"
    } else if status.disabled {
        "turned off"
    } else if module.is_some() {
        "available, not loaded (sudo zoi system livepatch load)"
    } else {
        "no live patch installed for this kernel"
    };
    line("Live patch", state);
    if let Some(patch) = &status.available {
        list(
            if status.active() {
                "Fixed"
            } else {
                "Would fix"
            },
            &patch.fixes
        );
        list("Needs a reboot into a newer kernel", &patch.needs_reboot);
    }
}

/// `zoi system boot status`: what starts by itself in the system under `root`,
/// what of it failed, and what starts next.
///
/// # Errors
///
/// Returns an error if there is no bootloader.
fn print_boot_status(root: &std::path::Path) -> Result<()> {
    use zoi_system::steps;

    let tries = steps::settings(root).tries;
    if let Some(failure) = steps::recorded_failure(root) {
        for line in crate::cmd::snapshot::failure_lines(root, &failure) {
            println!("{line}");
        }
        println!();
    }
    if tries == 0 {
        println!(
            "Starts are not counted (tries = 0 in system.lua): the first \
             entry of the boot menu always starts."
        );
        return Ok(());
    }
    if !zoi_core::utils::is_effective_root() {
        println!("Run this as root to see how each one started.");
        return Ok(());
    }
    let counts = steps::counts(root)?;
    if counts.is_empty() {
        println!(
            "Starts are not counted here: the bootloader has no place to \
             write that down, or your own settings say what starts."
        );
        return Ok(());
    }
    if counts.len() == 1 {
        println!(
            "Starts are not counted: there is nothing else to start, so {} \
             always starts.",
            counts
                .first()
                .map(|count| steps::describe(root, &count.id))
                .unwrap_or_default()
        );
        return Ok(());
    }
    println!("{}", "Started by itself, in this order:".bold());
    let mut next = None;
    for count in &counts {
        let what = steps::describe(root, &count.id);
        let state = match count.used {
            0 => String::new(),
            1 => "1 start that was not completed".to_string(),
            n => format!("{n} starts that were not completed")
        };
        println!("  {what:<44} {state}");
        if next.is_none() && count.used < tries {
            next = Some(what);
        }
    }
    println!(
        "{} {}",
        "At the next restart:".bold(),
        next.unwrap_or_else(|| "the boot menu waits for you".to_string())
    );
    println!("Each is tried {tries} time(s) before the next one.");
    Ok(())
}

/// The `zoi system list` table: id, creation time, state (pinned, rolled
/// back), the transactions behind each generation and its packages.
#[must_use]
pub fn format_generations(
    gens: &[zoi_system::generation::Generation]
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<5} {:<24} {:<20} {:<8} {:<38} Packages",
        "ID", "Created At", "State", "Snapshot", "Transactions"
    );
    let _ = writeln!(out, "{:-<129}", "");
    for generation in gens {
        let mut state = Vec::new();
        if generation.pinned {
            state.push("pinned");
        }
        if generation.rolled_back {
            state.push("rolled back");
        }
        if generation.boot_failed {
            state.push("boot failed");
        }
        let transactions = generation.transactions();
        let transactions = if transactions.is_empty() {
            "-".to_string()
        } else {
            transactions.join(", ")
        };
        let _ = writeln!(
            out,
            "{:<5} {:<24} {:<20} {:<8} {:<38} {}",
            generation.id,
            generation.created_at.strftime("%Y-%m-%d %H:%M:%S UTC"),
            if state.is_empty() {
                "-".to_string()
            } else {
                state.join(", ")
            },
            generation
                .snapshot
                .map_or_else(|| "-".to_string(), |n| n.to_string()),
            transactions,
            generation.packages.join(", ")
        );
    }
    out
}

/// Adds the settings files just written (such as `/etc/vconsole.conf` and
/// `/etc/locale.conf`) to what the packages' deferred `PostTransaction`
/// hooks match, and returns what failed.
///
/// The package install's hooks are deferred to `hooks` (see
/// [`crate::cmd::post_transaction::Batch`]), so they run once, after the
/// settings exist: the initramfs hook triggers on those files too, and its
/// initramfs gets the console keymap and locale. Hooks run against the
/// sysroot, so the settings only count when the sysroot is the target being
/// built (`--root` names it, or there is no `--root` and the target is
/// `/`): otherwise they would change a different system.
fn rerun_hooks_for_settings(
    hooks: &crate::cmd::post_transaction::Batch,
    target: &std::path::Path,
    changed: &[String]
) -> Vec<String> {
    if changed.is_empty() {
        return Vec::new();
    }
    let sysroot = zoi_core::sysroot::get_sysroot()
        .and_then(|root| std::fs::canonicalize(root).ok())
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    let target =
        std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    if sysroot != target {
        println!(
            "{} Not running hooks for the new settings: the target is not the \
             root Zoi is working on (pass the target as --root).",
            "::".dimmed()
        );
        return Vec::new();
    }
    hooks.add(
        zoi_core::types::Scope::System,
        crate::pkg::hooks::global::HookTargets {
            operation: "install".to_string(),
            files: changed.to_vec(),
            packages: Vec::new()
        }
    )
}

/// The filesystems part of the build plan: a table of the declared
/// filesystems, or a note that none are declared. An image (such as a live
/// system) declares none, and `/etc/fstab` is then left as it is.
#[must_use]
pub fn build_plan_filesystems(
    config: &zoi_system::config::SystemConfig
) -> String {
    use comfy_table::presets::UTF8_FULL_CONDENSED;
    use comfy_table::{Cell, Color, Table};

    if config.filesystems.is_empty() {
        return "No filesystems declared: /etc/fstab is left as it is."
            .dimmed()
            .to_string();
    }

    let mut fs_table = Table::new();
    fs_table
        .load_style(UTF8_FULL_CONDENSED.with_rounded_corners())
        .set_header(vec![
            Cell::new("Action").fg(Color::Yellow),
            Cell::new("Device").fg(Color::Yellow),
            Cell::new("FS Type").fg(Color::Yellow),
            Cell::new("Mount Point").fg(Color::Yellow),
            Cell::new("Options").fg(Color::Yellow),
        ]);
    for fs in &config.filesystems {
        fs_table.add_row(vec![
            Cell::new("Configure (fstab)").fg(Color::Blue),
            Cell::new(&fs.device),
            Cell::new(&fs.fs_type),
            Cell::new(&fs.mount).fg(Color::Cyan),
            Cell::new(fs.options.as_deref().unwrap_or("defaults")),
        ]);
    }
    fs_table.to_string()
}

/// Prints a summary of the system build plan.
fn print_build_summary(
    target: &str,
    config: &zoi_system::config::SystemConfig,
    dry_run: bool
) {
    use comfy_table::presets::UTF8_FULL_CONDENSED;
    use comfy_table::{Cell, Color, Table};

    println!("\n{}", " ZoiOS Build Plan ".bold().on_blue().white());
    if dry_run {
        println!(
            "{}",
            " [DRY-RUN MODE - NO CHANGES WILL BE MADE] "
                .on_yellow()
                .black()
                .bold()
        );
    }
    println!("{} {}\n", "Target Root:".bold(), target.cyan());

    println!("{}", " 1. Filesystem & Partitioning ".bold().underline());
    println!("{}\n", build_plan_filesystems(config));

    // System Info
    let mut sys_table = Table::new();
    sys_table
        .load_style(UTF8_FULL_CONDENSED.with_rounded_corners())
        .set_header(vec![
            Cell::new("Property").fg(Color::Yellow),
            Cell::new("Value").fg(Color::Yellow),
        ]);

    sys_table.add_row(vec![
        Cell::new("Hostname"),
        Cell::new(config.system.hostname.as_deref().unwrap_or("zoios"))
            .fg(Color::Cyan),
    ]);
    let keyboard = config
        .system
        .keyboard
        .as_ref()
        .and_then(|k| k.layout.clone());
    let dns = config.system.dns.as_ref().map(|dns| match dns {
        DnsSetting::Name(name) => name.clone(),
        DnsSetting::Servers(servers) => servers.join(" ")
    });
    let ntp = config.system.ntp.map(|on| if on { "on" } else { "off" });
    for (name, value) in [
        ("Timezone", config.system.timezone.as_deref()),
        ("Locale", config.system.locale.as_deref()),
        ("Console keymap", config.system.keymap.as_deref()),
        ("Keyboard layout", keyboard.as_deref()),
        ("Network", config.system.network.as_deref()),
        ("DNS", dns.as_deref()),
        ("NTP", ntp)
    ] {
        sys_table.add_row(vec![
            Cell::new(name),
            Cell::new(value.unwrap_or("not set")),
        ]);
    }

    println!("{}", " 2. System Configuration ".bold().underline());
    println!("{sys_table}\n");

    // Packages
    println!("{}", " 3. Packages ".bold().underline());
    println!(
        "{} base packages will be installed from the registry.\n",
        config.packages.len().to_string().green().bold()
    );

    let mut pkg_list = String::new();
    for (i, pkg) in config.packages.iter().enumerate() {
        let _ = write!(pkg_list, "{}", pkg.cyan());
        if i < config.packages.len() - 1 {
            pkg_list.push_str(", ");
        }
        if (i + 1) % 5 == 0 {
            pkg_list.push('\n');
        }
    }
    println!("{pkg_list}\n");
}

/// Prints whether the bootloader starts through shim, and whether shim knows
/// the key.
fn print_shim_status(
    root: &std::path::Path,
    loader: zoi_system::secure_boot::Loader,
    esp: &std::path::Path,
    policy: &zoi_system::secure_boot::Policy
) {
    use zoi_system::shim::{self, KeyState};

    if !shim::is_placed(root, loader, esp) {
        println!("{} not set up", "Shim:".bold());
        return;
    }
    let state = policy.key.as_ref().map(|key| shim::key_state(root, key));
    println!("{} set up", "Shim:".bold());
    match state {
        Some(Ok(state)) => {
            let label = match state {
                KeyState::Enrolled => state.label().green(),
                KeyState::Waiting => state.label().yellow(),
                KeyState::Missing => state.label().red()
            };
            println!("{} {label}", "Key in shim:".bold());
            if state == KeyState::Missing {
                println!(
                    "{} to enroll it, {}",
                    "Note:".yellow(),
                    shim::enroll_advice()
                );
            }
        }
        Some(Err(e)) => {
            println!("{} not known: {e:#}", "Key in shim:".bold());
        }
        None => {}
    }
}

/// Prints `zoi system secure-boot status`: the firmware's state, the
/// signing policy and key, the LSMs running, and each boot file that has
/// to be signed under Secure Boot.
fn print_secure_boot_status() {
    use zoi_system::secure_boot::{self, Loader, Policy, Signature};

    let root = zoi_system::kernel::system_root();
    let boot = zoi_system::kernel::configured_boot(&root);
    let policy = Policy::for_root(&root, boot.secure_boot.as_ref());
    // What the settings decide is not known without them, and a key others
    // cannot see looks like none.
    let hidden = boot.denied
        || (policy.key.is_none() && !zoi_core::utils::is_effective_root());
    let unknown = if hidden {
        Some("not known, this needs root")
    } else if boot.problem.is_some() {
        Some("not known")
    } else {
        None
    };
    println!("{} {}", "Secure Boot:".bold(), policy.state.label());
    let signing = match (policy.required, policy.sign) {
        _ if unknown.is_some() => unknown.unwrap_or_default().yellow(),
        (true, _) => "required (every boot file must be signed)".green(),
        (false, true) => "on (a key is present)".green(),
        (false, false) => "off".normal()
    };
    println!("{} {signing}", "Signing:".bold());
    match &policy.key {
        _ if unknown.is_some() => println!(
            "{} {}",
            "Key:".bold(),
            unknown.unwrap_or_default().yellow()
        ),
        Some(key) => println!(
            "{} {} (certificate {})",
            "Key:".bold(),
            key.key.display(),
            key.cert.display()
        ),
        None => println!(
            "{} none in {}{}",
            "Key:".bold(),
            policy.source.label(),
            if policy.state == secure_boot::SecureBootState::SetupMode {
                ": the firmware is in setup mode, so `sbctl create-keys` and \
                 `sbctl enroll-keys --microsoft` can enroll one"
            } else {
                ""
            }
        )
    }
    if let Ok(lsm) = std::fs::read_to_string("/sys/kernel/security/lsm") {
        println!("{} {}", "Running LSMs:".bold(), lsm.trim());
    }
    if let Ok(lockdown) =
        std::fs::read_to_string("/sys/kernel/security/lockdown")
    {
        println!("{} {}", "Lockdown:".bold(), lockdown.trim());
    }
    if let Some(note) =
        zoi_system::security::lockdown_note(&root, boot.lockdown, &policy)
    {
        println!("{} {note}", "Warning:".yellow());
    }
    let no_settings = if boot.denied {
        Some("not known, this needs root")
    } else {
        boot.problem.as_ref().map(|_| "not known")
    };
    println!(
        "{} {}",
        "Kernel command line:".bold(),
        no_settings.unwrap_or(&boot.cmdline)
    );

    let bootloader =
        zoi_system::boot::detect_bootloader_in(&root, boot.bootloader.as_ref())
            .ok();
    let loader = bootloader
        .as_ref()
        .map_or(Loader::Other, |b| Loader::from_name(b.name()));
    println!(
        "{} {}{}",
        "Bootloader:".bold(),
        bootloader.as_ref().map_or("none found", |b| b.name()),
        if no_settings.is_some() {
            " (as found on the disk; the one in system.lua is not known)"
        } else {
            ""
        }
    );
    let efi_dir = boot.bootloader.as_ref().and_then(|b| b.efi_dir.as_deref());
    let esp = secure_boot::esp_dir(&root, efi_dir);
    let uki_dirs: Vec<std::path::PathBuf> = bootloader
        .as_ref()
        .and_then(|b| b.uki_dir())
        .into_iter()
        .collect();
    if !hidden && let Some(esp) = &esp {
        print_shim_status(&root, loader, esp, &policy);
    }
    let mut files =
        secure_boot::boot_files(&root, loader, esp.as_deref(), &uki_dirs);
    if hidden {
        // The EFI partition is often closed to users: missing may be hidden.
        files.retain(|file| !matches!(file.signature, Signature::Missing));
    }
    if let Some(problem) = boot.problem.as_ref().filter(|_| !hidden) {
        println!("{} {problem}", "Warning:".yellow());
    }
    if hidden {
        println!(
            "{} parts of this can only be read by root: run it with sudo to \
             see everything, all boot files included.",
            "Note:".yellow()
        );
    }
    if files.is_empty() {
        if !hidden {
            println!("No boot files to sign were found.");
        }
        return;
    }
    println!("{}", "Boot files:".bold());
    for file in files {
        let state = match file.signature {
            Signature::Signed => file.signature.label().green(),
            Signature::Unsigned | Signature::Missing => {
                file.signature.label().red()
            }
            Signature::NotPe => file.signature.label().yellow()
        };
        println!(
            "  {state:<10} {} ({})",
            file.path.display(),
            file.what.dimmed()
        );
    }
}

/// Runs a `zoi system snapshot` subcommand: comparing and restoring files
/// here, the others through `zoid`.
///
/// # Errors
///
/// Returns an error if the daemon cannot be reached or reports one, or the
/// files cannot be compared or restored.
#[cfg(unix)]
fn run_snapshot_command(command: SnapshotSubcommands, yes: bool) -> Result<()> {
    let request = match command {
        #[cfg(target_os = "linux")]
        SnapshotSubcommands::Status { number, to } => {
            return crate::cmd::snapshot_files::status(number, to);
        }
        #[cfg(target_os = "linux")]
        SnapshotSubcommands::Diff { number, paths, to } => {
            return crate::cmd::snapshot_files::diff(number, to, &paths);
        }
        #[cfg(target_os = "linux")]
        SnapshotSubcommands::Restore { number, paths } => {
            return crate::cmd::snapshot_files::restore(number, &paths, yes);
        }
        #[cfg(not(target_os = "linux"))]
        SnapshotSubcommands::Status { .. }
        | SnapshotSubcommands::Diff { .. }
        | SnapshotSubcommands::Restore { .. } => {
            let _ = yes;
            return Err(anyhow!("Snapshots are only available on ZoiOS."));
        }
        SnapshotSubcommands::Notice { file, desktop } => {
            return crate::cmd::snapshot::notice(file.as_deref(), desktop);
        }
        SnapshotSubcommands::List => {
            let response = send_request(Request::ListSnapshots)?;
            if let Response::Snapshots(snapshots) = response {
                let booted = zoi_system::snapshot::BtrfsLayout::detect()
                    .and_then(|layout| layout.booted_snapshot());
                if snapshots.is_empty() {
                    println!("No snapshots.");
                } else {
                    print!(
                        "{}",
                        crate::cmd::snapshot::format_snapshots(
                            &snapshots, booted
                        )
                    );
                }
                return Ok(());
            }
            return handle_response(response);
        }
        SnapshotSubcommands::Create { description } => {
            Request::CreateSnapshot(description)
        }
        SnapshotSubcommands::Rollback { number, force } => {
            let booted = || {
                zoi_system::snapshot::BtrfsLayout::detect()
                    .and_then(|layout| layout.booted_snapshot())
            };
            let number = number.or_else(booted).ok_or_else(|| {
                anyhow!(
                    "Which snapshot? The system does not run from one. See \
                     'zoi system snapshot list'."
                )
            })?;
            println!(
                "Rolling back to snapshot {}...",
                number.to_string().yellow()
            );
            Request::RollbackSnapshot(number, force)
        }
        SnapshotSubcommands::Delete { number } => {
            Request::DeleteSnapshot(number)
        }
        SnapshotSubcommands::Pin { number } => {
            Request::PinSnapshot(number, true)
        }
        SnapshotSubcommands::Unpin { number } => {
            Request::PinSnapshot(number, false)
        }
    };
    handle_response(send_request(request)?)
}

/// Handles the response from the system daemon.
///
/// # Errors
///
/// Returns the daemon's error, if it reports one.
#[cfg(unix)]
pub fn handle_response(response: Response) -> Result<()> {
    match response {
        Response::Ok => println!("{}", "Operation successful.".green()),
        Response::Success(msg) => println!("{} {}", "Success:".green(), msg),
        Response::Status(msg) => println!("Daemon status: {}", msg.cyan()),
        Response::Error(err) => return Err(anyhow!("Daemon error: {err}")),
        Response::Failed {
            message,
            code,
            details
        } => {
            return Err(code.mark_with(anyhow!("{message}"), details));
        }
        Response::Generations(_) | Response::Snapshots(_) => {
            return Err(anyhow!("Unexpected response from daemon"));
        }
    }
    Ok(())
}

/// A copy of the host's `/etc/resolv.conf`, and where to mount it in the
/// chroot. That is the target's `/etc/resolv.conf`, or, when that is a
/// symlink into `/run` (systemd-resolved's
/// `/run/systemd/resolve/stub-resolv.conf`), the file it points to, which
/// lives on the chroot's empty `/run` tmpfs. `None` when the host has no
/// resolv.conf or the target has nothing to mount over.
#[cfg(target_os = "linux")]
fn host_resolv_conf_copy(
    target: &std::path::Path
) -> Option<(tempfile::NamedTempFile, std::path::PathBuf)> {
    let target_file = target.join("etc/resolv.conf");
    let meta = std::fs::symlink_metadata(&target_file).ok()?;
    let guest = if meta.is_symlink() {
        let link = std::fs::read_link(&target_file).ok()?;
        let link = if link.is_absolute() {
            link
        } else {
            std::path::Path::new("/etc").join(link)
        };
        let link = zoi_system::settings::normalize_guest_path(&link);
        if !link.starts_with("/run/") {
            return None;
        }
        link
    } else {
        std::path::PathBuf::from("/etc/resolv.conf")
    };
    let content = std::fs::read("/etc/resolv.conf").ok()?;
    let mut file = tempfile::NamedTempFile::new().ok()?;
    std::io::Write::write_all(&mut file, &content).ok()?;
    // Readable by every user in the chroot, like the real file.
    std::fs::set_permissions(
        file.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o644)
    )
    .ok()?;
    Some((file, guest))
}

/// Copies the host's synced registries into the target sysroot, so a
/// `zoi system distro build` target can resolve and download packages
/// without a separate `zoi sync --root`.
///
/// Must run after the sysroot is set to the target. The host keeps synced
/// registries in two places: the system database (`zoi sync` as root, as in
/// CI or `sudo mkparlex`) and the invoking user's (`zoi sync` before `sudo`).
/// Each registry is copied from whichever of them was synced last. Only
/// registry data is copied (each registry's directory and `<handle>.db`);
/// the host's `local.db`, which records what is installed on the host, never
/// is. A registry the target already has is replaced by the host's copy, so
/// a build into an existing target installs and updates from the registry
/// the host just synced (and validated the packages against), not the one
/// an earlier build left. Registries only the target has are left alone.
///
/// # Errors
///
/// Returns an error if the host has no synced registry, or copying fails.
pub(crate) fn seed_target_registries() -> Result<()> {
    // From an offline package set (`--archives`), its verified registries
    // are the only source: the target gets them in its own database, which
    // then serves the build as usual, and its keyring the keys they are
    // verified by.
    let set = crate::cmd::offline_set::active();
    if let Some(set) = set {
        zoi_core::utils::set_db_dir_override(None);
        zoi_sync::offline_set::import_keys(&set.root, &set.manifest)?;
    }
    let target = zoi_resolver::resolve::get_db_root()?;
    let mut hosts = match set {
        Some(set) => vec![set.db_root.clone()],
        None => vec![
            zoi_core::utils::get_host_system_data_dir()
                .join("pkgs")
                .join("db"),
            zoi_resolver::resolve::get_host_db_root()?,
        ]
    };
    hosts.retain(|host| host != &target);
    hosts.dedup();

    // When a registry was last synced: its database, or its directory.
    let synced_at = |root: &std::path::Path, handle: &str| {
        let db = root.join(format!("{handle}.db"));
        std::fs::metadata(&db)
            .or_else(|_| std::fs::metadata(root.join(handle)))
            .and_then(|m| m.modified())
            .ok()
    };
    // Each registry (a directory in a host database) and the host database
    // it was synced to most recently.
    let mut latest: std::collections::BTreeMap<String, std::path::PathBuf> =
        std::collections::BTreeMap::new();
    for host in &hosts {
        let Ok(entries) = std::fs::read_dir(host) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let handle = entry.file_name().to_string_lossy().to_string();
            let newer = latest.get(&handle).is_none_or(|current| {
                synced_at(host, &handle) > synced_at(current, &handle)
            });
            if newer {
                latest.insert(handle, host.clone());
            }
        }
    }

    let replace =
        |src: &std::path::Path, dst: &std::path::Path| -> Result<()> {
            if let Ok(meta) = std::fs::symlink_metadata(dst) {
                if meta.is_dir() {
                    std::fs::remove_dir_all(dst)?;
                } else {
                    std::fs::remove_file(dst)?;
                }
            }
            zoi_core::utils::copy_dir_all(src, dst)?;
            Ok(())
        };

    let mut seeded = 0;
    for (handle, host) in &latest {
        std::fs::create_dir_all(&target)?;
        replace(&host.join(handle), &target.join(handle))?;
        let db_name = format!("{handle}.db");
        if host.join(&db_name).is_file() {
            // With the changes that are only in its journal yet, and
            // without the journal of the one an earlier build left.
            zoi_db::copy_database(
                &host.join(&db_name),
                &target.join(&db_name)
            )?;
        }
        seeded += 1;
    }

    if seeded == 0
        && !std::fs::read_dir(&target).is_ok_and(|mut e| e.next().is_some())
    {
        return Err(anyhow!(
            "No synced registries found on the host ({}). Run 'zoi sync' \
             first.",
            hosts
                .iter()
                .map(|h| h.display().to_string())
                .collect::<Vec<_>>()
                .join(" or ")
        ));
    }
    if seeded > 0 {
        println!(
            "{} Copied {seeded} synced registr{} from the host into the \
             target.",
            "::".bold().blue(),
            if seeded == 1 { "y" } else { "ies" }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `echo` adds a line break, which is not part of the password; spaces
    /// are.
    #[test]
    fn a_piped_secret_loses_only_its_last_line_break() {
        let secret = |text: &'static str| secret_from(text.as_bytes());
        assert_eq!(secret("hunter2\n").expect("secret"), "hunter2");
        assert_eq!(secret("hunter2\r\n").expect("secret"), "hunter2");
        assert_eq!(secret(" a b ").expect("secret"), " a b ");
        assert_eq!(secret("a\n\n").expect("secret"), "a\n");
        assert!(secret("").is_err());
        assert!(secret("\n").is_err());
    }
}
