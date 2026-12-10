use std::collections::HashMap;
use std::process::Command;

use anyhow::Result;
use colored::Colorize;

/// A command that ran and did not succeed: it exited with a non-zero code,
/// or a signal ended it.
///
/// `zoi run` and `zoi env` exit with the command's code when they fail
/// because of one (see [`CommandFailed::exit_code`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandFailed {
    /// What failed, as the message names it (`Task 'build'`, `Command`).
    pub what: String,
    /// The code the command exited with, or `None` when a signal ended it.
    pub code: Option<i32>,
    /// The signal that ended the command, if one did.
    pub signal: Option<i32>
}

impl CommandFailed {
    /// Builds the failure for a command that ended with `status`.
    pub fn from_status(what: &str, status: std::process::ExitStatus) -> Self {
        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;
        Self {
            what: what.to_string(),
            code: status.code(),
            signal
        }
    }

    /// The code Zoi exits with for this failure: the command's own code, or
    /// `128 + signal` as shells report a command a signal ended.
    pub fn exit_code(&self) -> i32 {
        match (self.code, self.signal) {
            (Some(code), _) => code,
            (None, Some(signal)) => 128 + signal,
            (None, None) => 1
        }
    }
}

impl std::fmt::Display for CommandFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.code, self.signal) {
            (Some(code), _) => {
                write!(f, "{} exited with code {code}", self.what)
            }
            (None, Some(signal)) => {
                write!(f, "{} was ended by signal {signal}", self.what)
            }
            (None, None) => write!(f, "{} failed", self.what)
        }
    }
}

impl std::error::Error for CommandFailed {}

/// Runs a shell command with the provided environment variables.
///
/// # Errors
///
/// Returns an error if the command fails to start, or a [`CommandFailed`]
/// if it does not succeed.
pub fn run_shell_command<S: ::std::hash::BuildHasher>(
    command_str: &str,
    envs: &HashMap<String, String, S>
) -> Result<()> {
    run_named_shell_command("Command", command_str, envs)
}

/// Runs a shell command with the provided environment variables; a failure
/// names it `what` (`Task 'build'`, say).
///
/// # Errors
///
/// Returns an error if the command fails to start, or a [`CommandFailed`]
/// if it does not succeed.
pub fn run_named_shell_command<S: ::std::hash::BuildHasher>(
    what: &str,
    command_str: &str,
    envs: &HashMap<String, String, S>
) -> Result<()> {
    println!("> {}", command_str.cyan());
    let status = get_shell_command(command_str).envs(envs).status()?;

    if !status.success() {
        return Err(CommandFailed::from_status(what, status).into());
    }
    Ok(())
}

/// Returns a `std::process::Command` configured to run a shell command.
///
/// On Windows, it uses `pwsh`. On other platforms, it uses `bash`.
pub fn get_shell_command(command_str: &str) -> Command {
    if cfg!(target_os = "windows") {
        let mut cmd = Command::new("pwsh");
        cmd.arg("-Command").arg(command_str);
        cmd
    } else {
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(command_str);
        cmd
    }
}
