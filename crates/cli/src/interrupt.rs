//! Stopping an install or update cleanly on Ctrl+C.
//!
//! Ended in the middle, Zoi would leave some packages new and some old. While
//! a [`Guard`] lives, Ctrl+C (`SIGINT`) and `SIGTERM` let the packages that
//! are being installed finish, start no others, and the command then undoes
//! what it did, as after a package that failed. Before anything is installed
//! they end Zoi at once as always, and so does a second Ctrl+C. (Not a second
//! `SIGTERM`: `timeout` sends two.) Once every package is installed, the
//! command finishes.
//!
//! A signal that is ignored (`nohup`, a background job of a script) or has a
//! handler already is left alone: [`InterruptGuard`] has it while an
//! ephemeral session lives, and the daemon its own. The guard of
//! [`crate::unattended`] is only about `SIGHUP`, so the order of the two does
//! not matter.
//!
//! What is part of the change (hooks, boot tools) ignores Ctrl+C, see
//! [`zoi_core::process::outlive_terminal`].
//!
//! On Windows nothing changes.
//!
//! [`InterruptGuard`]: crate::cmd::shell::InterruptGuard

use std::sync::atomic::{AtomicBool, Ordering};

use crate::pkg::install::pipeline;

/// Whether a [`Guard`] lives: one started inside another changes nothing.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Turns Ctrl+C into a clean stop until it is dropped.
#[must_use = "dropping it ends the protection"]
pub struct Guard {
    /// Whether this is the one that started it.
    first: bool,
    /// Keeps the machine from shutting down meanwhile.
    _awake: crate::awake::Awake,
    /// What the signals did before.
    #[cfg(unix)]
    previous: Vec<(nix::sys::signal::Signal, nix::sys::signal::SigAction)>
}

/// From now on, Ctrl+C stops running installs instead of ending Zoi, and a
/// shutdown is held off (see [`crate::awake`]).
pub fn start() -> Guard {
    let first = !ACTIVE.swap(true, Ordering::SeqCst);
    if first {
        pipeline::reset_stop();
    }
    Guard {
        first,
        _awake: crate::awake::hold(),
        #[cfg(unix)]
        previous: if first { unix::catch() } else { Vec::new() }
    }
}

/// [`start`], for what changes packages from the first moment and cannot be
/// left before it is done.
pub fn start_change() -> Guard {
    let guard = start();
    pipeline::note_install_started();
    guard
}

#[cfg(unix)]
pub(crate) use unix::{catch_default, end_by, tell};

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.first {
            return;
        }
        #[cfg(unix)]
        for (signal, action) in &self.previous {
            // SAFETY: It is what was set before this module changed it.
            let _ = unsafe { nix::sys::signal::sigaction(*signal, action) };
        }
        pipeline::reset_stop();
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// How it is done on Unix.
#[cfg(unix)]
mod unix {
    use nix::errno::Errno;
    use nix::sys::signal::{
        SaFlags, SigAction, SigHandler, SigSet, Signal, raise, sigaction
    };

    use crate::pkg::install::pipeline;

    /// What the user is told at the first Ctrl+C.
    const NOTICE: &[u8] = b"\nStopping as soon as that is safe. \
Press Ctrl+C again to end now.\n";

    /// Tells the user that the first Ctrl+C was noticed. Safe to call from a
    /// signal handler.
    pub(crate) fn tell() {
        zoi_core::screen::tidy();
        let _ = nix::unistd::write(std::io::stderr(), NOTICE);
    }

    /// Ends Zoi by `signal`, once the signal handler this is called from
    /// returns.
    pub(crate) fn end_by(signal: std::os::raw::c_int) {
        let Ok(signal) = Signal::try_from(signal) else {
            return;
        };
        zoi_core::screen::end();
        let default = SigAction::new(
            SigHandler::SigDfl,
            SaFlags::empty(),
            SigSet::empty()
        );
        // SAFETY: The default action runs no code of ours.
        let _ = unsafe { sigaction(signal, &default) };
        let _ = raise(signal);
    }

    /// Lets `action` handle `signal` if nothing else does and it is not
    /// ignored. Returns what it did before, or `None` when nothing changed.
    ///
    /// # Safety
    ///
    /// The handler of `action` may only do what is allowed in a signal
    /// handler.
    pub(crate) unsafe fn catch_default(
        signal: Signal,
        action: &SigAction
    ) -> Option<SigAction> {
        // The live line only catches them to go away before Zoi ends, which
        // `end_by` does too.
        zoi_core::screen::release_signals();
        // SAFETY: As the caller promises.
        let previous = unsafe { sigaction(signal, action) }.ok()?;
        if matches!(previous.handler(), SigHandler::SigDfl) {
            return Some(previous);
        }
        // SAFETY: It is what was set just before.
        let _ = unsafe { sigaction(signal, &previous) };
        None
    }

    /// Catches the signals. Returns what they did before.
    pub(super) fn catch() -> Vec<(Signal, SigAction)> {
        let action = SigAction::new(
            SigHandler::Handler(stop_or_end),
            SaFlags::SA_RESTART,
            SigSet::empty()
        );
        [Signal::SIGINT, Signal::SIGTERM]
            .into_iter()
            .filter_map(|signal| {
                // SAFETY: `stop_or_end` only uses atomics and calls that are
                // allowed in a signal handler.
                unsafe { catch_default(signal, &action) }
                    .map(|previous| (signal, previous))
            })
            .collect()
    }

    /// Asks the running installs to stop, or ends Zoi by the signal when
    /// there is nothing to undo yet or it was asked before.
    extern "C" fn stop_or_end(signal: std::os::raw::c_int) {
        let errno = Errno::last_raw();
        if !pipeline::install_started() {
            end_by(signal);
        } else if !pipeline::request_stop() {
            tell();
        } else if signal == Signal::SIGINT as std::os::raw::c_int {
            end_by(signal);
        }
        Errno::set_raw(errno);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::{Command, Output};

    use nix::sys::signal::{Signal, raise};

    use crate::pkg::install::pipeline;

    /// Set for the test binary when it runs as the program under test: when
    /// it is interrupted (`before` or `during` an install), or `terminate`.
    const ROLE: &str = "ZOI_TEST_INTERRUPT";

    /// Runs this test binary as a program that runs only [`the_program`].
    fn run(role: &str) -> Output {
        Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", "interrupt::tests::the_program", "--nocapture"])
            .env(ROLE, role)
            .output()
            .expect("the program runs")
    }

    /// Not a test: what the others run.
    #[test]
    fn the_program() {
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        // However the tests were started.
        for signal in [Signal::SIGINT, Signal::SIGTERM] {
            let default = nix::sys::signal::SigHandler::SigDfl;
            // SAFETY: The default action runs no code of ours.
            unsafe { nix::sys::signal::signal(signal, default) }
                .expect("a signal's action");
        }
        let _guard = super::start();
        if role != "before" {
            pipeline::note_install_started();
        }
        if role == "terminate" {
            raise(Signal::SIGTERM).expect("a signal");
            raise(Signal::SIGTERM).expect("a signal");
            assert!(pipeline::stop_requested());
            println!("still there");
            return;
        }
        raise(Signal::SIGINT).expect("a signal");
        println!("after the first");
        raise(Signal::SIGINT).expect("a signal");
        println!("after the second");
    }

    #[test]
    fn an_interrupt_before_the_install_ends_zoi() {
        let output = run("before");
        assert_eq!(output.status.signal(), Some(Signal::SIGINT as i32));
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(!text.contains("after the first"), "{text}");
    }

    #[test]
    fn sigterm_lets_it_clean_up_too() {
        let output = run("terminate");
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("still there"), "{text}");
    }

    #[test]
    fn an_interrupt_during_the_install_lets_it_clean_up() {
        let output = run("during");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("after the first"), "{text}");
        assert!(!text.contains("after the second"), "{text}");
        assert_eq!(output.status.signal(), Some(Signal::SIGINT as i32));
        let told = String::from_utf8_lossy(&output.stderr);
        assert!(told.contains("Press Ctrl+C again"), "{told}");
    }
}
