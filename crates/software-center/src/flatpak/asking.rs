//! Asking the helper that has Flatpak's library.
//!
//! It is started for each request, as the user, and is given what
//! [`super::protocol`] says. It may be another version, hang, crash or say
//! nonsense: each is an error that says so, and nothing is waited for
//! without end but a download that goes on, which can be cancelled.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};

use super::protocol::{Message, PULSE, Reply, Request, VERSION, receive, send};
use super::{Flatpak, Installation, protocol};
use crate::process::{Cancelled, Means, Stopper, plain};

/// The name of the helper.
const HELPER: &str = "zoi-software-center-flatpak";

/// Where it is installed: a directory for programs that only other programs
/// start. Who builds the Software Center can choose another one.
const LIBEXEC: &str = match option_env!("ZOI_LIBEXEC_DIR") {
    Some(dir) => dir,
    None => "/usr/libexec"
};

/// How long the helper may say nothing at all: it says that it is there
/// every [`PULSE`] seconds.
pub(super) const SILENCE: Duration = Duration::from_secs(6 * PULSE);

/// How long it may take to end once it has nothing more to do.
const ENDING: Duration = Duration::from_secs(5);

/// How often it is looked whether something took too long.
const OFTEN: Duration = Duration::from_millis(100);

/// The most that is read of what it says to standard error.
const COMPLAINTS: u64 = 64 * 1024;

/// The most messages an answer has: the largest remotes offer some ten
/// thousand things.
const MOST: usize = 500_000;

/// Where Flatpak stops downloading a step and starts to put it in place, in
/// percent.
const DOWNLOADED: u8 = 97;

/// The error of a helper that cannot start, as Flatpak's library is not
/// there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoLibrary;

impl std::fmt::Display for NoLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Flatpak's library (libflatpak) is missing.")
    }
}

impl std::error::Error for NoLibrary {}

/// The package with Flatpak's library in the distributions of `family`,
/// where that is known.
#[must_use]
pub fn library_package(family: &str) -> Option<&'static str> {
    match family {
        "debian" | "suse" => Some("libflatpak0"),
        "fedora" => Some("flatpak-libs"),
        // There it comes with the command.
        "arch" | "zoios" => Some("flatpak"),
        _ => None
    }
}

/// Where the helper is: beside this program, as in an `AppImage` and where
/// it is built, or else where it is installed. Neither `PATH` nor anything
/// else in the environment has a say in it.
pub(super) fn helper() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|this| Some(this.parent()?.join(HELPER)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| Path::new(LIBEXEC).join(HELPER))
}

impl From<&Installation> for protocol::Place {
    fn from(installation: &Installation) -> Self {
        match installation {
            Installation::User => Self::User,
            Installation::System => Self::System,
            Installation::Named(name) => Self::Named(name.clone())
        }
    }
}

/// Whether a step that is `percent` done can still be cancelled.
pub(super) fn can_stop(percent: u8, removes: bool) -> bool {
    !removes && percent < DOWNLOADED
}

/// A helper that runs. It ends with this.
struct Running {
    /// Its process.
    child: Child,
    /// Its input. When that ends, it cancels what it does.
    input: Option<Arc<Mutex<ChildStdin>>>,
    /// How long it may take to end.
    ending: Duration
}

impl Running {
    /// Says `value` to it. One that is gone is noticed when it is heard.
    fn say(&self, value: &impl serde::Serialize) {
        if let Some(input) = &self.input {
            let mut input =
                input.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = send(&mut *input, value);
        }
    }

    /// What cancels it.
    fn means(&self) -> Option<Means> {
        self.input.clone().map(Means::Helper)
    }

    /// What it ended with, if it does in time.
    fn end(&mut self) -> Option<ExitStatus> {
        self.input = None;
        let end = Instant::now() + self.ending;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => return None
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.end().is_none() {
            // It may have ended just now.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The start of what `pipe` brings. All of it is read: a full pipe would
/// stop the helper.
fn complaints(pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (tell, told) = channel();
    std::thread::spawn(move || {
        let mut start = Vec::new();
        let mut pipe = pipe.take(COMPLAINTS);
        let _ = pipe.read_to_end(&mut start);
        // Nobody waits any more, perhaps.
        let _ = tell.send(start);
        let _ = std::io::copy(&mut pipe.into_inner(), &mut std::io::sink());
    });
    told
}

/// How a program ended, in words.
fn how_ended(status: ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;

        use nix::sys::signal::Signal;

        if let Some(number) = status.signal() {
            return Signal::try_from(number).map_or_else(
                |_| format!("It was ended by the signal {number}."),
                |signal| format!("It was ended by {signal}.")
            );
        }
    }
    status
        .code()
        .map_or_else(String::new, |code| format!("Its exit code was {code}."))
}

/// Why a helper ended that had not done what it was asked, when it ended with
/// `status`, if that is known, and complained of `said`.
fn why_ended(status: Option<ExitStatus>, said: &str) -> anyhow::Error {
    let code = status.and_then(|status| status.code());
    // glibc: `error while loading shared libraries: libflatpak.so.0: …`;
    // musl: `Error loading shared library libflatpak.so.0: …`.
    if code == Some(127) && said.contains("loading shared librar") {
        return NoLibrary.into();
    }
    let last = said
        .lines()
        .map(plain)
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or_default();
    let end = "The part of the Software Center that works with Flatpak ended \
               too early.";
    if last.is_empty() {
        let how = status.map(how_ended).unwrap_or_default();
        anyhow!("{}", format!("{end} {how}").trim_end())
    } else {
        anyhow!("{end} It said: {last}")
    }
}

/// The error of a helper that took too long.
fn too_slow() -> anyhow::Error {
    anyhow!("There was no answer in time.")
}

impl Flatpak {
    /// Starts the helper.
    fn start(&self) -> Result<Running> {
        let path = self.helper();
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    anyhow!(
                        "A part of the Software Center is missing: {}. \
                         Install the Software Center again.",
                        path.display()
                    )
                } else {
                    anyhow!("{} could not be started: {e}", path.display())
                }
            })?;
        let input = child.stdin.take().map(|i| Arc::new(Mutex::new(i)));
        Ok(Running {
            child,
            input,
            ending: ENDING.min(self.limit)
        })
    }

    /// Asks the helper for `request`, and gives what it says to `hear`,
    /// whose answer it gets. `stopper` cancels it while it can be cancelled.
    ///
    /// All of it may take `limit`, but only until everything that is about
    /// to be done is known: from then on it tells how far it is.
    ///
    /// # Errors
    ///
    /// Returns [`Cancelled`], [`NoLibrary`], why the helper did not do it in
    /// Flatpak's words, or what is wrong with the helper.
    pub(super) fn talk(
        &self,
        request: &Request,
        limit: Option<Duration>,
        stopper: &Stopper,
        hear: &mut dyn FnMut(Message) -> Option<Reply>
    ) -> Result<()> {
        let mut running = self.start()?;
        let ended = self.converse(&mut running, request, limit, stopper, hear);
        // Its input is only at its end when nobody has it any more.
        stopper.set(None);
        ended
    }

    /// The part of [`Self::talk`] while the helper runs.
    fn converse(
        &self,
        running: &mut Running,
        request: &Request,
        limit: Option<Duration>,
        stopper: &Stopper,
        hear: &mut dyn FnMut(Message) -> Option<Reply>
    ) -> Result<()> {
        let output = running.child.stdout.take().context("no output")?;
        let errors = running.child.stderr.take().context("no output")?;
        let errors = complaints(errors);
        let (tell, told) = sync_channel(1024);
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let line = receive::<Message>(&mut output);
                let is_last = !matches!(line, Ok(Some(_)));
                if tell.send(line).is_err() || is_last {
                    return;
                }
            }
        });

        let start = Instant::now();
        let mut end = limit.map(|limit| start + limit);
        let mut greeted = false;
        let mut can_cancel = true;
        let mut heard = start;
        let mut cancelled = None;
        loop {
            let now = Instant::now();
            if greeted && can_cancel && stopper.is_asked() {
                cancelled.get_or_insert(now);
            }
            let is_late = end.is_some_and(|end| now >= end)
                || !greeted && now >= start + self.limit
                || now >= heard + self.silence
                || cancelled.is_some_and(|at| now >= at + self.silence);
            if is_late {
                return Err(too_slow());
            }
            let message = match told.recv_timeout(OFTEN) {
                Err(RecvTimeoutError::Timeout) => continue,
                Ok(Ok(Some(message))) => message,
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
                    bail!(nonsense());
                }
                // It ended.
                _ => {
                    stopper.set(None);
                    let status = running.end();
                    let said = errors
                        .recv_timeout(Duration::from_secs(1))
                        .unwrap_or_default();
                    let said = String::from_utf8_lossy(&said).into_owned();
                    return Err(why_ended(status, &said));
                }
            };
            heard = Instant::now();
            match message {
                Message::Hello { protocol } if !greeted => {
                    if protocol != VERSION {
                        bail!(
                            "The Software Center was updated while it was \
                             open, or not all of it was. Close it and open it \
                             again; if that does not help, install it again."
                        );
                    }
                    greeted = true;
                    running.say(request);
                    stopper.set(running.means());
                }
                Message::Hello { .. } => bail!(nonsense()),
                _ if !greeted => bail!(nonsense()),
                Message::Alive => {}
                Message::Done => return Ok(()),
                Message::Failed { cancelled, why } => {
                    if cancelled && stopper.is_asked() {
                        return Err(Cancelled.into());
                    }
                    let why = plain(&why);
                    if why.trim().is_empty() {
                        bail!("Flatpak stopped without saying why.");
                    }
                    bail!("{}", why.trim());
                }
                message => {
                    match &message {
                        Message::Ready(_) => end = None,
                        Message::Progress {
                            percent, removes, ..
                        } => {
                            let can = can_stop(*percent, *removes);
                            if can != can_cancel {
                                can_cancel = can;
                                stopper.set(
                                    can.then(|| running.means()).flatten()
                                );
                            }
                        }
                        _ => {}
                    }
                    if let Some(reply) = hear(message) {
                        running.say(&reply);
                    }
                }
            }
        }
    }

    /// What the helper tells for `request`, one that changes nothing for
    /// people, within `limit`.
    ///
    /// # Errors
    ///
    /// Returns why it could not be told: see [`Self::talk`].
    pub(super) fn told(
        &self,
        request: &Request,
        limit: Duration
    ) -> Result<Vec<Message>> {
        let mut all = Vec::new();
        self.talk(request, Some(limit), &Stopper::default(), &mut |message| {
            if all.len() < MOST {
                all.push(message);
            }
            None
        })?;
        anyhow::ensure!(all.len() < MOST, "{}", nonsense());
        Ok(all)
    }
}

/// What to say of a helper that does not keep to the protocol.
fn nonsense() -> &'static str {
    "The part of the Software Center that works with Flatpak said something \
     that makes no sense, so it was stopped."
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status `raw`, as the system has it: the signal, or the exit code
    /// in the next byte.
    #[cfg(unix)]
    fn status(raw: i32) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt as _;

        ExitStatus::from_raw(raw)
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_library_is_told_from_a_crash() {
        for missing in [
            "x: error while loading shared libraries: libflatpak.so.0: cannot \
             open shared object file: No such file or directory",
            "Error loading shared library libflatpak.so.0: No such file"
        ] {
            assert!(
                why_ended(Some(status(127 << 8)), missing).is::<NoLibrary>()
            );
        }
        for (status, said) in [
            (
                Some(status(127 << 8)),
                "x: symbol lookup error: undefined symbol: a"
            ),
            (Some(status(1 << 8)), "loading shared libraries"),
            (None, "")
        ] {
            let error = why_ended(status, said);
            assert!(!error.is::<NoLibrary>(), "{error:#}");
            assert!(error.to_string().contains("ended too early"));
            assert!(error.to_string().contains(said));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_says_nothing_is_told_of_by_how_it_ended() {
        for (raw, how) in [
            (1 << 8, "ended too early. Its exit code was 1."),
            (11, "ended too early. It was ended by SIGSEGV."),
            (64, "ended too early. It was ended by the signal 64.")
        ] {
            let error = why_ended(Some(status(raw)), "\n").to_string();
            assert!(error.ends_with(how), "{error}");
        }
        let error = why_ended(Some(status(11)), "assertion failed").to_string();
        assert!(error.ends_with("It said: assertion failed"), "{error}");
    }

    #[test]
    fn a_library_is_named_as_the_distribution_does() {
        assert_eq!(library_package("debian"), Some("libflatpak0"));
        assert_eq!(library_package("fedora"), Some("flatpak-libs"));
        assert_eq!(library_package("other"), None);
    }

    /// Only its place decides which helper is started.
    #[test]
    fn the_helper_is_beside_the_program_or_where_it_is_installed() {
        let path = helper();
        assert!(path.is_absolute());
        assert!(path.ends_with(HELPER));
    }

    #[cfg(unix)]
    mod talking {
        use super::*;
        use crate::flatpak::Found;
        use crate::testing::fake::Fake;

        /// What a helper whose answer to everything is `lines` comes to.
        fn error_of(lines: &str) -> String {
            let fake = Fake::new();
            let flatpak = fake.flatpak();
            fake.helper_says(lines);
            let error = flatpak
                .told(&Request::Installations, Duration::from_secs(20))
                .expect_err("it is no answer");
            format!("{error:#}")
        }

        /// The greeting.
        const HELLO: &str = r#"{"hello":{"protocol":1}}"#;

        #[test]
        fn a_helper_that_says_nonsense_is_stopped() {
            for lines in [
                "nonsense".to_string(),
                "{}".to_string(),
                format!("{HELLO}\nnonsense"),
                format!("{HELLO}\n{HELLO}"),
                // Before the greeting.
                "\"done\"".to_string(),
                format!("{HELLO}\n{{\"unknown\":1}}")
            ] {
                let error = error_of(&lines);
                assert!(error.contains("makes no sense"), "{lines}: {error}");
            }
        }

        #[test]
        fn a_helper_of_another_version_is_not_used() {
            let error = error_of(r#"{"hello":{"protocol":99}}"#);
            assert!(error.contains("open it again"), "{error}");
        }

        #[test]
        fn a_helper_that_ends_too_early_is_told_of() {
            for lines in ["", HELLO] {
                let error = error_of(lines);
                assert!(error.contains("ended too early"), "{error}");
            }
            let fake = Fake::new();
            let flatpak = fake.flatpak();
            fake.helper_crashes();
            let error = flatpak
                .told(&Request::Installations, Duration::from_secs(20))
                .expect_err("it crashes");
            let error = format!("{error:#}");
            assert!(error.contains("ended too early"), "{error}");
            assert!(error.contains("assertion failed"), "{error}");
        }

        #[test]
        fn a_line_without_end_is_not_read_for_ever() {
            let fake = Fake::new();
            let flatpak = fake.flatpak();
            fake.helper_never_ends_a_line();
            let error = flatpak
                .told(&Request::Installations, Duration::from_secs(60))
                .expect_err("it is no answer");
            assert!(format!("{error:#}").contains("makes no sense"));
        }

        #[test]
        fn a_helper_that_hangs_is_not_waited_for() {
            let fake = Fake::new();
            let mut flatpak = fake.flatpak();
            fake.hang(r#"{"unused""#);
            let request = Request::Unused {
                at: protocol::Place::User
            };
            let before = Instant::now();
            let short = Duration::from_millis(300);
            flatpak.limit = short;
            let error = flatpak.told(&request, short).expect_err("it hangs");
            assert!(format!("{error:#}").contains("no answer in time"));

            // Also where the work itself may take as long as it wants.
            flatpak.silence = short;
            let error = flatpak
                .talk(&request, None, &Stopper::default(), &mut |_| None)
                .expect_err("it hangs");
            assert!(format!("{error:#}").contains("no answer in time"));
            assert!(before.elapsed() < Duration::from_secs(20));
        }

        #[test]
        fn what_is_missing_is_told_apart() {
            let fake = Fake::new();
            fake.without_library();
            assert_eq!(fake.found(), Found::NoLibrary);

            let fake = Fake::new();
            fake.without_helper();
            let Found::Failing(why) = fake.found() else {
                panic!("{:?}", fake.found());
            };
            assert!(why.contains("Install the Software Center"), "{why}");
        }
    }
}
