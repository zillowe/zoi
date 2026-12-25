//! Finishing what changes files after whoever started it is gone.
//!
//! A command that installs, removes or updates must not end halfway because
//! its output has no reader any more: a terminal or a window was closed, an
//! SSH connection broke, or `head` had read enough. Zoi would end at its next
//! message then (`println!` panics when it cannot write) or by the `SIGHUP`
//! of a closed terminal, with packages half replaced and the boot files of a
//! new kernel not written. While a [`Guard`] lives, it goes on instead and
//! its messages go nowhere.
//!
//! The programs Zoi runs meanwhile (build tools, the user's programs) start
//! with the usual reaction to signals. Those that are part of the change
//! (hooks, what writes the boot files) are made to outlive the terminal where
//! they are started, by [`zoi_core::process::outlive_terminal`].
//!
//! On Windows nothing changes.

/// Keeps Zoi working without a reader until it is dropped.
#[must_use = "dropping it ends the protection"]
pub struct Guard {
    /// Whether this is the one that started it.
    #[cfg_attr(not(unix), allow(dead_code))]
    first: bool
}

impl Drop for Guard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.first {
            release();
        }
    }
}

/// From now on, a closed terminal or a reader that left does not end Zoi.
pub fn start() -> Guard {
    #[cfg(unix)]
    let first = unix::start();
    #[cfg(not(unix))]
    let first = false;
    Guard { first }
}

impl Guard {
    /// Ends the protection for a program of the user's that runs next: it
    /// gets the terminal or the reader as Zoi was given them, also when they
    /// are gone by now.
    pub fn hand_over(self) {
        #[cfg(unix)]
        if self.first {
            unix::release(true);
        }
        drop(self);
    }
}

/// Ends the protection before its [`Guard`] is dropped: this process is about
/// to exit or to become another program, neither of which drops anything.
pub fn release() {
    #[cfg(unix)]
    unix::release(false);
}

/// How it is done on Unix.
#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{IsTerminal as _, PipeReader, PipeWriter, Read as _, Write};
    use std::os::fd::{AsFd, BorrowedFd};
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    use std::sync::{Mutex, PoisonError};
    use std::thread::JoinHandle;

    use nix::errno::Errno;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use nix::sys::signal::{
        SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction
    };

    /// What is undone at the end; `None` while nothing is protected.
    static CURRENT: Mutex<Option<State>> = Mutex::new(None);

    /// The most that is still passed on once the end was asked for: a program
    /// left running in the background may never stop printing.
    const MAX_REST: usize = 1024 * 1024;

    /// What is undone at the end.
    struct State {
        /// What `SIGHUP` did before, when this module changed it.
        hangup: Option<SigAction>,
        /// The watched outputs.
        outputs: Vec<Output>
    }

    /// Which of Zoi's two outputs something is about.
    #[derive(Clone, Copy)]
    struct Streams {
        /// Standard output.
        out: bool,
        /// Standard error.
        err: bool
    }

    impl Streams {
        /// Sends them to `target` from now on.
        fn go_to(self, target: BorrowedFd<'_>) {
            if self.out {
                let _ = nix::unistd::dup2_stdout(target);
            }
            if self.err {
                let _ = nix::unistd::dup2_stderr(target);
            }
        }

        /// Sends them nowhere from now on.
        fn go_nowhere(self) {
            if let Ok(null) = File::options().write(true).open("/dev/null") {
                self.go_to(null.as_fd());
            }
        }
    }

    /// An output that is watched.
    struct Output {
        /// What goes there.
        streams: Streams,
        /// Where it really goes.
        real: File,
        /// Whether a thread passes it on there.
        relayed: bool,
        /// Dropped to end the thread.
        stop: PipeWriter,
        /// The thread, which tells whether the reader is gone.
        thread: JoinHandle<bool>
    }

    /// Where an output goes.
    struct Target {
        /// A handle of its own to it.
        file: File,
        /// Whether it is a terminal, not a pipe or a socket.
        terminal: bool,
        /// What tells two targets apart.
        id: (u64, u64)
    }

    /// Where `fd` goes, if that can go away.
    fn target_of(fd: BorrowedFd<'_>) -> Option<Target> {
        let file = File::from(fd.try_clone_to_owned().ok()?);
        let metadata = file.metadata().ok()?;
        let kind = metadata.file_type();
        let terminal = file.is_terminal();
        (terminal || kind.is_fifo() || kind.is_socket()).then(|| Target {
            terminal,
            id: (metadata.dev(), metadata.ino()),
            file
        })
    }

    /// Does nothing about a signal. Unlike an ignored one, a signal with a
    /// handler is back to its default in the programs Zoi starts.
    extern "C" fn go_on(_signal: std::os::raw::c_int) {}

    /// Keeps `SIGHUP` from ending Zoi. Returns what it did before, or `None`
    /// when it did not end Zoi already: `nohup` ignores it for Zoi and its
    /// programs, and an ephemeral session stops and cleans up.
    fn outlive_hangup() -> Option<SigAction> {
        let action = SigAction::new(
            SigHandler::Handler(go_on),
            SaFlags::SA_RESTART,
            SigSet::empty()
        );
        // SAFETY: `go_on` does nothing.
        let previous = unsafe { sigaction(Signal::SIGHUP, &action) }.ok()?;
        if matches!(previous.handler(), SigHandler::SigDfl) {
            return Some(previous);
        }
        // SAFETY: It is what was set just before.
        let _ = unsafe { sigaction(Signal::SIGHUP, &previous) };
        None
    }

    /// Starts the protection, unless it is on already.
    pub(super) fn start() -> bool {
        let mut current =
            CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
        if current.is_some() {
            return false;
        }
        let hangup = outlive_hangup();

        let _ = std::io::stdout().flush();
        let out = target_of(std::io::stdout().as_fd());
        let err = target_of(std::io::stderr().as_fd());
        let mut outputs = Vec::new();
        match (out, err) {
            // `2>&1`: one thread for both keeps their lines in order.
            (Some(out), Some(err)) if out.id == err.id && out.id.1 != 0 => {
                let both = Streams {
                    out: true,
                    err: true
                };
                outputs.extend(watch(out, both));
            }
            (out, err) => {
                let one = |out| Streams { out, err: !out };
                outputs.extend(out.and_then(|t| watch(t, one(true))));
                outputs.extend(err.and_then(|t| watch(t, one(false))));
            }
        }
        *current = Some(State { hangup, outputs });
        true
    }

    /// Ends the protection. What was printed has reached its reader then. An
    /// output whose reader is gone goes nowhere, or with `as_given` where it
    /// went at the start.
    pub(super) fn release(as_given: bool) {
        let state = CURRENT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(state) = state else {
            return;
        };
        let _ = std::io::stdout().flush();
        for output in state.outputs {
            if output.relayed {
                output.streams.go_to(output.real.as_fd());
            }
            drop(output.stop);
            let gone = output.thread.join().unwrap_or_default();
            if gone && as_given {
                output.streams.go_to(output.real.as_fd());
            } else if gone {
                // Nobody reads the last messages either.
                output.streams.go_nowhere();
            }
        }
        if let Some(hangup) = state.hangup {
            // SAFETY: It is what was set before this module changed it.
            let _ = unsafe { sigaction(Signal::SIGHUP, &hangup) };
        }
    }

    /// Watches `target`, where `streams` go.
    fn watch(target: Target, streams: Streams) -> Option<Output> {
        let (stopped, stop) = std::io::pipe().ok()?;
        let file = target.file.try_clone().ok()?;
        let thread = std::thread::Builder::new().name("zoi-output".into());
        if target.terminal {
            // It stays connected to Zoi, for progress bars and questions.
            let thread = thread
                .spawn(move || wait_for_hangup(&file, &stopped, streams))
                .ok()?;
            return Some(Output {
                streams,
                real: target.file,
                relayed: false,
                stop,
                thread
            });
        }
        // Only a pipe that never loses its reader is safe to write to: when
        // the reader leaves, the very next line would fail already.
        let (input, writer) = std::io::pipe().ok()?;
        let thread = thread.spawn(move || relay(input, &stopped, file)).ok()?;
        streams.go_to(writer.as_fd());
        Some(Output {
            streams,
            real: target.file,
            relayed: true,
            stop,
            thread
        })
    }

    /// Waits until there is something to do for `first` or `stopped`.
    /// Returns what there is for each, or `None` when it cannot tell.
    fn wait(
        first: BorrowedFd<'_>,
        wanted: PollFlags,
        stopped: &PipeReader
    ) -> Option<(PollFlags, bool)> {
        let mut fds = [
            PollFd::new(first, wanted),
            PollFd::new(stopped.as_fd(), PollFlags::POLLIN)
        ];
        loop {
            match poll(&mut fds, PollTimeout::NONE) {
                Ok(_) => break,
                Err(Errno::EINTR) => {}
                Err(_) => return None
            }
        }
        let [first, stopped] = fds;
        Some((first.revents()?, stopped.any()?))
    }

    /// Passes on what is written to `input` to `output`, and reads on when
    /// nobody takes it. Returns whether that happened.
    fn relay(
        mut input: PipeReader,
        stopped: &PipeReader,
        mut output: File
    ) -> bool {
        let mut gone = false;
        let mut rest = MAX_REST;
        let mut buffer = vec![0; 16 * 1024];
        loop {
            let Some((ready, stop)) =
                wait(input.as_fd(), PollFlags::POLLIN, stopped)
            else {
                return gone;
            };
            if ready.is_empty() || rest == 0 {
                // Only the request to stop is left.
                return gone;
            }
            let count = match input.read(&mut buffer) {
                Ok(0) => return gone,
                Ok(count) => count,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    continue;
                }
                Err(_) => return gone
            };
            if stop {
                rest = rest.saturating_sub(count);
            }
            gone = gone
                || output
                    .write_all(buffer.get(..count).unwrap_or_default())
                    .is_err();
        }
    }

    /// Waits until `terminal` is closed, and sends `streams` nowhere then.
    /// Returns whether it was.
    fn wait_for_hangup(
        terminal: &File,
        stopped: &PipeReader,
        streams: Streams
    ) -> bool {
        let Some((state, _)) =
            wait(terminal.as_fd(), PollFlags::empty(), stopped)
        else {
            return false;
        };
        let closed = state.intersects(PollFlags::POLLHUP | PollFlags::POLLERR);
        if closed {
            streams.go_nowhere();
        }
        closed
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command, Stdio};

    /// Set for the test binary when it runs as the program under test: what
    /// it does (`leave`, `stay`, `start_programs` or `keep_handler`).
    const ROLE: &str = "ZOI_TEST_UNATTENDED";

    /// The file it writes once its work is done.
    const MARKER: &str = "ZOI_TEST_UNATTENDED_MARKER";

    /// This test binary as a program that runs only [`the_program`].
    fn program(role: &str) -> Command {
        let mut command =
            Command::new(std::env::current_exe().expect("the test binary"));
        command
            .args(["--exact", "unattended::tests::the_program", "--nocapture"])
            .env(ROLE, role)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Not a test: what the others run.
    #[test]
    fn the_program() {
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        #[cfg(target_os = "linux")]
        if role == "start_programs" {
            start_programs();
            return;
        }
        if role == "keep_handler" {
            keep_handler();
            return;
        }
        end_at_hangup();
        let guard = super::start();
        if role == "leave" {
            println!("ready");
            // Until the other side is gone.
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            nix::sys::signal::raise(nix::sys::signal::Signal::SIGHUP)
                .expect("a signal");
        }
        for n in 0..3000 {
            println!("line {n}");
        }
        eprintln!("an error");
        if let Some(marker) = std::env::var_os(MARKER) {
            std::fs::write(marker, "done").expect("the marker");
        }
        drop(guard);
        println!("after");
    }

    /// Makes `SIGHUP` end this program, however the tests were started.
    fn end_at_hangup() {
        use nix::sys::signal::{SigHandler, Signal, signal};

        // SAFETY: The default action runs no code of ours.
        unsafe { signal(Signal::SIGHUP, SigHandler::SigDfl) }
            .expect("a signal's action");
    }

    /// Starts programs with the protection on and after it was handed over,
    /// and checks which signals they ignore.
    #[cfg(target_os = "linux")]
    fn start_programs() {
        let check = |when: &str| {
            let output = Command::new("cat")
                .arg("/proc/self/status")
                .output()
                .expect("cat runs");
            let status = String::from_utf8_lossy(&output.stdout);
            let ignored = status
                .lines()
                .find_map(|line| line.strip_prefix("SigIgn:"))
                .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
                .expect("the ignored signals");
            for signal in [
                nix::sys::signal::Signal::SIGHUP,
                nix::sys::signal::Signal::SIGPIPE
            ] {
                let bit = 1_u64 << (signal as i32 - 1);
                assert_eq!(ignored & bit, 0, "{signal} {when}");
            }
        };
        end_at_hangup();
        let guard = super::start();
        check("while it is on");
        guard.hand_over();
        check("after it");
    }

    /// Checks that a hangup still reaches an ephemeral session's own handler,
    /// with the protection on and after it.
    fn keep_handler() {
        use nix::sys::signal::{Signal, raise};

        use crate::cmd::shell::InterruptGuard;

        end_at_hangup();
        for on in [true, false] {
            let _interrupts = InterruptGuard::install();
            let guard = super::start();
            if on {
                raise(Signal::SIGHUP).expect("a signal");
                drop(guard);
            } else {
                guard.hand_over();
                raise(Signal::SIGHUP).expect("a signal");
            }
            assert!(InterruptGuard::interrupted(), "{on}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn programs_start_with_the_usual_signals() {
        let output = program("start_programs")
            .output()
            .expect("the program runs");
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn an_ephemeral_session_still_notices_a_hangup() {
        let output =
            program("keep_handler").output().expect("the program runs");
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn work_goes_on_when_the_reader_leaves() {
        let dir = tempfile::tempdir().expect("a directory");
        let marker = dir.path().join("marker");
        let mut child = program("leave")
            .env(MARKER, &marker)
            .spawn()
            .expect("the program starts");
        let mut output =
            BufReader::new(child.stdout.take().expect("its output"));
        let mut line = String::new();
        while !line.contains("ready") {
            line.clear();
            let count = output.read_line(&mut line).expect("a line");
            assert!(count > 0, "it ended early");
        }
        drop(output);
        drop(child.stderr.take());
        drop(child.stdin.take());
        let status = child.wait().expect("it ends");
        assert!(marker.is_file(), "it ended before its work: {status}");
        assert!(status.success(), "{status}");
    }

    #[test]
    fn everything_printed_arrives_in_order() {
        let output = program("stay").output().expect("the program runs");
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("line ") || *l == "after")
            .collect();
        // The harness prints the test's name before the first.
        assert!(lines.len() >= 3000, "{} lines", lines.len());
        assert_eq!(lines.last(), Some(&"after"));
        assert_eq!(lines.iter().rev().nth(1), Some(&"line 2999"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("an error"));
    }
}
