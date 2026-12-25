//! Ending the daemon without cutting off what it is doing.
//!
//! `SIGTERM` (`systemctl stop`, a shutdown, `zoid stop` without the socket)
//! and Ctrl+C let the packages being installed finish; the rest is undone,
//! and then the daemon ends. The `zoi` processes it started are told as
//! well, and waited for: systemd kills what is left once the daemon is gone.

use std::io::{PipeReader, PipeWriter};
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixListener;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{
    SaFlags, SigAction, SigHandler, SigSet, Signal, kill, raise, sigaction
};
use nix::unistd::Pid;
use zoi_core::process;

/// Written to by the signal handler, to wake [`wait_for_client`].
static WAKE: OnceLock<(PipeReader, PipeWriter)> = OnceLock::new();

/// The process IDs of the running programs, 0 where there is none. Atomics,
/// as the signal handler reads them.
static PIDS: [AtomicI32; 16] = [const { AtomicI32::new(0) }; 16];

/// How many programs and other [`Work`] run.
static RUNNING: Mutex<usize> = Mutex::new(0);

/// Notified when one of them ended.
static ENDED: Condvar = Condvar::new();

/// Sends `SIGTERM` to the running programs.
fn tell_programs() {
    for pid in &PIDS {
        let pid = pid.load(Ordering::SeqCst);
        if pid > 0 {
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
        }
    }
}

/// Notes that the daemon is to end. A second Ctrl+C ends it at once.
extern "C" fn end(signal: std::os::raw::c_int) {
    let errno = Errno::last_raw();
    let again = process::request_end();
    if signal == Signal::SIGTERM as std::os::raw::c_int {
        // Ctrl+C reaches them by itself.
        tell_programs();
    } else if again {
        let default = SigAction::new(
            SigHandler::SigDfl,
            SaFlags::empty(),
            SigSet::empty()
        );
        // SAFETY: The default action runs no code of ours.
        let _ = unsafe { sigaction(Signal::SIGINT, &default) };
        let _ = raise(Signal::SIGINT);
    }
    if let Some((_, wake)) = WAKE.get() {
        let _ = nix::unistd::write(wake, b"x");
    }
    Errno::set_raw(errno);
}

/// Catches `SIGTERM` and Ctrl+C from now on.
pub(crate) fn catch_signals() {
    if let Ok(pipe) = std::io::pipe() {
        let _ = WAKE.set(pipe);
    }
    let action = SigAction::new(
        SigHandler::Handler(end),
        SaFlags::SA_RESTART,
        SigSet::empty()
    );
    for signal in [Signal::SIGTERM, Signal::SIGINT] {
        // SAFETY: `end` only uses atomics and calls that are allowed in a
        // signal handler.
        if let Err(e) = unsafe { sigaction(signal, &action) } {
            eprintln!("Warning: failed to catch {signal}: {e}");
        }
    }
}

/// Waits for a client of `listener`. Returns `false` when the daemon is to
/// end instead.
pub(crate) fn wait_for_client(listener: &UnixListener) -> bool {
    let Some((wake, _)) = WAKE.get() else {
        return !process::end_requested();
    };
    while !process::end_requested() {
        let mut fds = [
            PollFd::new(listener.as_fd(), PollFlags::POLLIN),
            PollFd::new(wake.as_fd(), PollFlags::POLLIN)
        ];
        if poll(&mut fds, PollTimeout::NONE) != Err(Errno::EINTR) {
            return !process::end_requested();
        }
    }
    false
}

/// Something the daemon does not end in the middle of: it waits until this is
/// dropped.
pub(crate) struct Work(());

impl Work {
    /// Starts it, or returns `None` when the daemon is ending.
    pub(crate) fn start() -> Option<Self> {
        let mut running =
            RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        if process::end_requested() {
            return None;
        }
        *running += 1;
        Some(Self(()))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let mut running =
            RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        *running = running.saturating_sub(1);
        drop(running);
        ENDED.notify_all();
    }
}

/// A program that is told when the daemon ends, and waited for until this is
/// dropped.
pub(crate) struct Program {
    /// Where its process ID is, once it runs.
    slot: Option<&'static AtomicI32>,
    /// What keeps the daemon waiting.
    _work: Work
}

impl Program {
    /// Starts the program of `cmd`.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started, or the daemon is ending.
    pub(crate) fn start(cmd: &mut Command) -> std::io::Result<(Child, Self)> {
        let work = Work::start()
            .ok_or_else(|| std::io::Error::other("zoid is stopping"))?;
        let mut program = Self {
            slot: None,
            _work: work
        };
        let child = cmd.spawn()?;
        if let Ok(pid) = i32::try_from(child.id()) {
            program.slot = PIDS.iter().find(|slot| {
                slot.compare_exchange(
                    0,
                    pid,
                    Ordering::SeqCst,
                    Ordering::SeqCst
                )
                .is_ok()
            });
            if process::end_requested() {
                // Asked while it was being started.
                let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
            }
        }
        Ok((child, program))
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        if let Some(slot) = self.slot {
            slot.store(0, Ordering::SeqCst);
        }
    }
}

/// Tells the running programs to stop, waits for them, and lets no other
/// start.
pub(crate) fn end_programs() {
    let _ = process::request_end();
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    if *running > 0 {
        println!("Waiting for what is running to stop safely...");
        tell_programs();
    }
    drop(
        ENDED
            .wait_while(running, |running| *running > 0)
            .unwrap_or_else(PoisonError::into_inner)
    );
}

/// Whether the test `name` (its full path) is to go on, in a process of its
/// own: what asks a process to end is for all of it, other tests too.
/// Otherwise it ran there.
#[cfg(test)]
pub(crate) fn in_own_process(name: &str) -> bool {
    /// Set in the process of its own.
    const ALONE: &str = "ZOI_TEST_ALONE";
    if std::env::var_os(ALONE).is_some() {
        return true;
    }
    let test = std::env::current_exe().expect("the test binary");
    let output = Command::new(test)
        .args(["--exact", name])
        .env(ALONE, "1")
        .output()
        .expect("it runs");
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("1 passed"), "there is no test {name}: {said}");
    false
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::{Program, Work, end_programs, in_own_process};

    #[test]
    fn programs_are_told_and_waited_for() {
        if !in_own_process("ending::tests::programs_are_told_and_waited_for") {
            return;
        }
        // It takes a moment to clean up, as an install that is undone does.
        let mut cmd = Command::new("bash");
        cmd.args([
            "-c",
            "trap 'sleep 0.2; exit 7' TERM; echo ready; while :; do sleep \
             0.05; done"
        ])
        .stdout(std::process::Stdio::piped());
        let (mut child, program) = Program::start(&mut cmd).expect("it runs");
        let mut ready = [0; 5];
        std::io::Read::read_exact(
            child.stdout.as_mut().expect("its output"),
            &mut ready
        )
        .expect("it is ready");
        let waiting = std::thread::spawn(move || {
            let status = child.wait().expect("it ends");
            drop(program);
            status.code()
        });
        end_programs();
        assert_eq!(waiting.join().expect("no panic"), Some(7));
        assert!(Program::start(&mut Command::new("true")).is_err());
    }

    #[test]
    fn work_is_waited_for() {
        use std::sync::atomic::{AtomicBool, Ordering};

        /// Whether it is over.
        static DONE: AtomicBool = AtomicBool::new(false);
        if !in_own_process("ending::tests::work_is_waited_for") {
            return;
        }
        let work = Work::start().expect("nothing is ending");
        std::thread::spawn(move || {
            let _work = work;
            std::thread::sleep(std::time::Duration::from_millis(200));
            DONE.store(true, Ordering::SeqCst);
        });
        end_programs();
        assert!(DONE.load(Ordering::SeqCst));
        assert!(Work::start().is_none());
    }
}
