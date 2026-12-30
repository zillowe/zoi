//! Programs Zoi runs while it changes the system, and being asked to stop
//! meanwhile.
//!
//! Ctrl+C in a terminal and closing it reach every program started from it,
//! not only Zoi. A program the user runs through Zoi has to get them. One
//! that is part of a change to the system (a package's hook, a tool writing
//! the boot files) has to finish instead: Zoi finishes the running package
//! as well, and then undoes what it did.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, anyhow};

use crate::progress::Code;

/// Whether anything was installed or removed yet (see [`install_started`]).
static STARTED: AtomicBool = AtomicBool::new(false);

/// Whether the user asked to stop (see [`request_stop`]).
static STOP: AtomicBool = AtomicBool::new(false);

/// Whether this process is to end (see [`request_end`]).
static END: AtomicBool = AtomicBool::new(false);

/// What `zoi helper` exits with when it did its work, but was asked to stop
/// meanwhile: with `sudo`'s own terminal, only the helper gets Ctrl+C.
pub const DONE_BUT_STOP: i32 = 120;

/// Whether packages were installed or removed since [`reset_stop`]: before
/// that, stopping changes nothing and needs no cleaning up.
#[must_use]
pub fn install_started() -> bool {
    STARTED.load(Ordering::SeqCst)
}

/// Notes that packages are being installed or removed (see
/// [`install_started`]).
pub fn note_install_started() {
    STARTED.store(true, Ordering::SeqCst);
}

/// Asks what is running to stop like after a failure: the packages being
/// worked on are finished, no other is started, and the caller rolls back.
/// Returns whether it was asked for before. Safe to call from a signal
/// handler.
#[must_use = "says whether it was asked for before"]
pub fn request_stop() -> bool {
    STOP.swap(true, Ordering::SeqCst)
}

/// Whether to stop (see [`request_stop`] and [`request_end`]).
#[must_use]
pub fn stop_requested() -> bool {
    STOP.load(Ordering::SeqCst) || end_requested()
}

/// Forgets an earlier [`request_stop`] and what was installed before.
pub fn reset_stop() {
    STOP.store(false, Ordering::SeqCst);
    STARTED.store(false, Ordering::SeqCst);
}

/// Like [`request_stop`], for good: the daemon ends after what it is doing.
/// Returns whether it was asked for before. Safe to call from a signal
/// handler.
#[must_use = "says whether it was asked for before"]
pub fn request_end() -> bool {
    END.swap(true, Ordering::SeqCst)
}

/// Whether this process is to end (see [`request_end`]).
#[must_use]
pub fn end_requested() -> bool {
    END.load(Ordering::SeqCst)
}

/// Whether the `zoi helper` that ended with `status` did its work. When it
/// was asked to stop meanwhile, so is this process.
#[must_use]
pub fn helper_succeeded(status: ExitStatus) -> bool {
    if status.code() == Some(DONE_BUT_STOP) {
        let _ = request_stop();
        return true;
    }
    status.success()
}

/// This Zoi as root through `sudo` or `doas`, in the same root as this
/// process. Its command is still to be added.
///
/// # Errors
///
/// Returns an error if there is neither `sudo` nor `doas`.
pub(crate) fn escalated_zoi() -> Result<Command> {
    let escalator =
        crate::utils::get_privilege_escalator().ok_or_else(|| {
            Code::Permission.mark(anyhow!(
                "This changes the system, which needs root, but neither \
                 'sudo' nor 'doas' was found."
            ))
        })?;
    let mut command = Command::new(escalator);
    command.arg(std::env::current_exe()?);
    if let Some(root) = crate::sysroot::get_sysroot() {
        command.arg("--root").arg(root);
    }
    Ok(command)
}

/// `zoi helper <subcommand>` as root, for a change of the system. Its
/// arguments are still to be added. This process holds the lock of the
/// system's packages from now on (see [`crate::lock::hold_system`]).
///
/// # Errors
///
/// Returns an error if there is neither `sudo` nor `doas`, or the lock
/// cannot be had.
pub fn root_helper(subcommand: &str) -> Result<Command> {
    let lock = crate::lock::hold_system()?;
    let mut command = escalated_zoi()?;
    for pattern in crate::overwrite::patterns() {
        command.arg("--overwrite").arg(pattern);
    }
    command.args(["helper", subcommand, "--lock", &lock]);
    Ok(command)
}

/// [`root_helper`] for what changes no packages, so that it does not wait for
/// who does.
///
/// # Errors
///
/// Returns an error if there is neither `sudo` nor `doas`.
pub fn root_helper_unlocked(subcommand: &str) -> Result<Command> {
    let mut command = escalated_zoi()?;
    command.args(["helper", subcommand]);
    Ok(command)
}

/// Lets this process go on when it is asked to stop, or its terminal is
/// closed.
///
/// On Windows nothing changes.
pub(crate) fn ignore_stop_signals() {
    #[cfg(unix)]
    for signal in [
        nix::sys::signal::Signal::SIGHUP,
        nix::sys::signal::Signal::SIGINT,
        nix::sys::signal::Signal::SIGTERM
    ] {
        // SAFETY: Ignoring a signal runs no code of ours.
        let _ = unsafe {
            nix::sys::signal::signal(
                signal,
                nix::sys::signal::SigHandler::SigIgn
            )
        };
    }
}

/// Lets the program of `cmd` go on when the terminal is closed or Ctrl+C is
/// typed in it.
///
/// It ignores the signals rather than running in a process group of its own:
/// a group in the background may not read the terminal, and `sudo` in a hook
/// could not ask for the password. While `sudo` and `doas` ask, they react
/// to Ctrl+C whatever they were started with, so the question can be left.
///
/// On Windows nothing changes.
pub fn outlive_terminal(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    ignore(
        cmd,
        &[
            nix::sys::signal::Signal::SIGHUP,
            nix::sys::signal::Signal::SIGINT
        ]
    );
    cmd
}

/// Lets the program of `cmd` go on when the terminal is closed. Ctrl+C still
/// reaches it: for other package managers, which know how to stop.
///
/// On Windows nothing changes.
pub fn outlive_hangup(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    ignore(cmd, &[nix::sys::signal::Signal::SIGHUP]);
    cmd
}

/// Starts the program of `cmd` with `signals` ignored.
#[cfg(unix)]
fn ignore(cmd: &mut Command, signals: &'static [nix::sys::signal::Signal]) {
    use std::os::unix::process::CommandExt as _;

    use nix::sys::signal::{SigHandler, signal};

    // SAFETY: It runs between `fork` and `exec`, where `signal` may be
    // called; ignoring a signal runs no code of ours.
    unsafe {
        cmd.pre_exec(move || {
            for ignored in signals {
                signal(*ignored, SigHandler::SigIgn)
                    .map_err(std::io::Error::from)?;
            }
            Ok(())
        });
    }
}

/// Waits until the user answered on standard input. Returns `false` when Zoi
/// was asked to stop first, which leaves the question.
#[must_use]
pub fn wait_for_answer() -> bool {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd as _;

        use nix::errno::Errno;
        use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

        let stdin = std::io::stdin();
        while !stop_requested() {
            let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, PollTimeout::from(200_u8)) {
                Ok(0) | Err(Errno::EINTR) => {}
                // Something to read, or nothing that can be waited for.
                _ => return true
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        !stop_requested()
    }
}

/// The lines a program writes to `output`, without their ends, until it
/// closes it. A byte that is not UTF-8 becomes a replacement character: to
/// stop reading there would lose the rest, and break the pipe of a program
/// that is still running.
pub fn output_lines(output: impl Read) -> impl Iterator<Item = String> {
    let mut reader = BufReader::new(output);
    std::iter::from_fn(move || {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        if line.ends_with(b"\n") {
            line.pop();
            if line.ends_with(b"\r") {
                line.pop();
            }
        }
        Some(String::from_utf8_lossy(&line).into_owned())
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::process::Command;

    use super::{outlive_hangup, outlive_terminal, output_lines};

    /// Which of `SIGHUP` (bit 0) and `SIGINT` (bit 1) the program of `cmd`,
    /// a `cat` of its own status, ignores.
    fn ignored(cmd: &mut Command) -> u64 {
        let output = cmd.output().expect("cat runs");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("SigIgn:"))
            .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
            .expect("the ignored signals")
            & 0b11
    }

    #[test]
    fn programs_ignore_what_they_should_outlive() {
        let cat = || {
            let mut cmd = Command::new("cat");
            cmd.arg("/proc/self/status");
            cmd
        };
        // What the tests were started with is inherited.
        let usual = ignored(&mut cat());
        assert_eq!(ignored(outlive_terminal(&mut cat())), 0b11);
        assert_eq!(ignored(outlive_hangup(&mut cat())), usual | 0b01);
    }

    #[test]
    fn output_in_another_encoding_is_read_to_its_end() {
        let output: &[u8] = b"caf\xc3\xa9\r\n\nbad \xff byte\nlast";
        let lines: Vec<String> = output_lines(output).collect();
        assert_eq!(lines, ["caf\u{e9}", "", "bad \u{fffd} byte", "last"]);
    }
}
