//! `zoi system kernel`: the kernels in `/boot`.

use anyhow::{Result, anyhow};
use clap::Subcommand;
use colored::Colorize;
use zoi_system::kernel::KernelStatus;

/// Commands for the kernels in `/boot`.
#[derive(Subcommand, Debug)]
pub enum KernelSubcommands {
    /// List the kernels: installed, and kept from earlier updates
    #[command(alias = "ls")]
    List,
    /// Remove a kernel kept from an earlier update, with its boot entry.
    /// Never the running one, or the only one known to start this machine
    Prune {
        /// Kernel version, as `zoi system kernel list` shows it
        version: String
    }
}

/// Runs `zoi system kernel` on the running system (or `--root`).
///
/// # Errors
///
/// Returns an error if the kernels cannot be read, or the kernel cannot be
/// pruned.
pub fn run(command: &KernelSubcommands) -> Result<()> {
    let root = zoi_system::kernel::system_root();
    match command {
        KernelSubcommands::List => {
            let kernels = zoi_system::kernel::kernel_status(&root)?;
            if kernels.is_empty() {
                println!("There is no kernel in /boot.");
                return Ok(());
            }
            let width = kernels
                .iter()
                .map(|k| k.version.len())
                .max()
                .unwrap_or_default();
            for kernel in &kernels {
                println!(
                    "{:<width$}  {:>10}  {}",
                    kernel.version,
                    zoi_core::utils::format_bytes(kernel.size),
                    describe(kernel)
                );
            }
        }
        KernelSubcommands::Prune { version } => {
            if !zoi_core::utils::is_effective_root() {
                return Err(anyhow!("removing a kernel needs root"));
            }
            let _lock = boot_lock()?;
            zoi_system::kernel::prune_kernel(&root, version)?;
            println!("{} Kernel {version} is gone.", "Success:".green());
        }
    }
    Ok(())
}

/// The store lock, for a command that writes the boot files: an update in
/// another terminal and `zoid` (after a rollback) write the same ones.
///
/// # Errors
///
/// Returns an error in a booted snapshot, whose `/boot` is that of the normal
/// system, or if another Zoi keeps the lock.
pub fn boot_lock() -> Result<zoi_core::lock::LockGuard> {
    zoi_system::snapshot::refuse_in_snapshot()?;
    zoi_core::lock::acquire_lock()
}

/// What `kernel` is, in words.
fn describe(kernel: &KernelStatus) -> String {
    let mut words = vec![if kernel.installed {
        "installed"
    } else {
        "kept"
    }];
    if kernel.running {
        words.push("running");
    }
    if !kernel.modules {
        words.push("no modules in this system");
    }
    words.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernels_are_described() {
        let mut kernel = KernelStatus {
            version: "6.12.1-1".to_string(),
            running: true,
            installed: true,
            modules: true,
            size: 1
        };
        assert_eq!(describe(&kernel), "installed, running");
        kernel.running = false;
        kernel.installed = false;
        kernel.modules = false;
        assert_eq!(describe(&kernel), "kept, no modules in this system");
    }
}
