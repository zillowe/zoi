//! Runs commands, hears what they say and cancels them.

use std::io::{BufRead as _, BufReader};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use zoi_core::progress::{self, Cancel, Changed, Code, Details, Event, Phase};

/// What `zoi audit` exits with when it found something: that is an answer.
const FOUND: i32 = 3;

/// What `zoi package verify` fails with when files are not as they were
/// installed: that is an answer too.
const UNLIKE: &str = "failed verification";

/// Runs Zoi as root so that it can be cancelled.
pub(crate) const CANCELLABLE: &str = include_str!("../data/run.sh");

/// How Zoi is run, by what is done with its standard output and how it can
/// be cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Way {
    /// It prints for people.
    Printing,
    /// It prints for people, and ends with [`FOUND`] when it found something.
    Finding,
    /// It prints for people, and fails when files are not as they were.
    Checking,
    /// It tells its progress, and cannot be cancelled.
    Telling,
    /// It tells its progress, and a signal cancels it.
    Signal,
    /// It tells its progress, and a line to [`CANCELLABLE`] cancels it.
    Line,
    /// It is Flatpak: it prints how far it is for people, which is read, asks
    /// in a terminal, which is answered, and a signal cancels it as long as
    /// it downloads.
    Percent
}

impl Way {
    /// Whether it tells its progress.
    pub(crate) fn tells(self) -> bool {
        matches!(self, Self::Telling | Self::Signal | Self::Line)
    }
}

/// What Zoi says while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// A line for people.
    Line(String),
    /// What it is doing.
    Progress(progress::Line)
}

/// The error of a command that was cancelled: no package is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("It was cancelled.")
    }
}

impl std::error::Error for Cancelled {}

/// How the command that runs is cancelled.
#[derive(Debug)]
enum Means {
    /// By a signal to this process.
    #[cfg(unix)]
    Signal(nix::unistd::Pid),
    /// By a line to it.
    Line(ChildStdin)
}

/// What a [`Stopper`] knows.
#[derive(Debug, Default)]
struct Stopping {
    /// Whether it was asked to stop.
    asked: bool,
    /// How, while a command runs that was not told yet.
    means: Option<Means>
}

impl Stopping {
    /// Tells the command to stop, once: a second signal could end it in the
    /// middle of a change.
    fn tell(&mut self) {
        match self.means.take() {
            #[cfg(unix)]
            Some(Means::Signal(pid)) => {
                // It may have ended just now.
                let _ = nix::sys::signal::kill(
                    pid,
                    nix::sys::signal::Signal::SIGTERM
                );
            }
            Some(Means::Line(mut stdin)) => {
                let _ = std::io::Write::write_all(&mut stdin, b"cancel\n");
            }
            None => {}
        }
    }
}

/// Cancels what [`crate::zoi::run`] or [`crate::flatpak::Flatpak::run`] does.
#[derive(Debug, Default)]
pub struct Stopper(Mutex<Stopping>);

impl Stopper {
    /// What it knows.
    fn lock(&self) -> std::sync::MutexGuard<'_, Stopping> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks the command to stop, and starts no other.
    pub fn stop(&self) {
        let mut state = self.lock();
        state.asked = true;
        state.tell();
    }

    /// Whether it was asked to stop.
    pub(crate) fn is_asked(&self) -> bool {
        self.lock().asked
    }

    /// Sets how the command that runs now is stopped, if it can be.
    fn set(&self, means: Option<Means>) {
        let mut state = self.lock();
        state.means = means;
        if state.asked {
            state.tell();
        }
    }
}

/// Keeps Windows from opening a console window for `command`.
pub(crate) fn without_console(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        /// Opens no console window for it.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(
            command,
            CREATE_NO_WINDOW
        );
    }
    command
}

/// `command` in English, whatever the user's language: what it prints is
/// read. Names in it stay as they are, which the plain `C` would not leave
/// them.
pub(crate) fn in_english(command: &mut Command) -> &mut Command {
    command.env("LC_ALL", "C.UTF-8").env_remove("LANGUAGE")
}

/// What `command` prints, when it ends within `limit`; otherwise it is ended.
/// It reads nothing. For commands that only look something up: one that waits
/// for a network that does not answer must not wait for ever.
///
/// # Errors
///
/// Returns an error if it does not start or takes too long.
pub(crate) fn output_within(
    command: &mut Command,
    limit: Duration
) -> Result<Output> {
    let end = Instant::now() + limit;
    let mut child = without_console(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().map(collected);
    let stderr = child.stderr.take().map(collected);
    let read = |printed: Option<mpsc::Receiver<Vec<u8>>>| match printed {
        // A program it started can keep the pipe open.
        Some(printed) => printed
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .ok(),
        None => Some(Vec::new())
    };
    let printed = read(stdout).zip(read(stderr));
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None if printed.is_none() || Instant::now() >= end => break None,
            None => std::thread::sleep(Duration::from_millis(5))
        }
    };
    if let (Some((stdout, stderr)), Some(status)) = (printed, status) {
        return Ok(Output {
            status,
            stdout,
            stderr
        });
    }
    // It may have ended just now.
    let _ = child.kill();
    let _ = child.wait();
    Err(anyhow!("There was no answer in time."))
}

/// All that `pipe` brings, read by a thread of its own: a full pipe would
/// stop the command.
fn collected(
    mut pipe: impl std::io::Read + Send + 'static
) -> mpsc::Receiver<Vec<u8>> {
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        // Nobody waits any more when it took too long.
        let _ = tell.send(bytes);
    });
    told
}

/// Where Flatpak stops downloading a part and starts to put it in place, in
/// percent.
const DOWNLOADED: u8 = 97;

/// Reads a line in which Flatpak tells how far it is, such as
/// `Installing 1/2… ████▌  45%  1.2 MB/s  00:05`.
fn flatpak_progress(text: &str) -> Option<progress::Line> {
    let (doing, rest) = text.split_once('…')?;
    let (verb, count) = doing.split_once(' ').unwrap_or((doing, "1/1"));
    let removes = match verb {
        "Installing" | "Updating" => false,
        "Uninstalling" => true,
        _ => return None
    };
    let (part, parts) = count.split_once('/')?;
    let (part, parts): (u32, u32) = (part.parse().ok()?, parts.parse().ok()?);
    let percent = if rest.trim().is_empty() {
        0
    } else {
        let (before, _) = rest.split_once('%')?;
        before
            .split_whitespace()
            .last()?
            .parse::<u8>()
            .ok()?
            .min(100)
    };
    let done = part.checked_sub(1)?.checked_mul(100)?;
    let whole = done.checked_add(percent.into())?.checked_div(parts)?;
    let (phase, cancel) = if removes || percent >= DOWNLOADED {
        (Phase::Change, Cancel::No)
    } else {
        (Phase::Download, Cancel::Now)
    };
    Some(progress::Line {
        event: Event::Phase { phase, cancel },
        percent: Some(u8::try_from(whole).unwrap_or(100).min(100))
    })
}

/// Reads what Flatpak prints on `stdout`, and tells `cancellable` whenever
/// it starts or stops that a signal may end it. Returns the lines for
/// people.
fn read_flatpak(
    stdout: impl std::io::Read,
    cancellable: &dyn Fn(bool),
    say: &(dyn Fn(Said) + Sync)
) -> Vec<String> {
    let mut printed = Vec::new();
    let mut last = None;
    let mut may_stop = true;
    each_line(stdout, |text| {
        let Some(line) = flatpak_progress(&text) else {
            printed.push(text.clone());
            say(Said::Line(text));
            return;
        };
        if last.as_ref() == Some(&line) {
            return;
        }
        let now = matches!(
            line.event,
            Event::Phase {
                cancel: Cancel::Now,
                ..
            }
        );
        if now != may_stop {
            may_stop = now;
            cancellable(now);
        }
        last = Some(line.clone());
        say(Said::Progress(line));
    });
    printed
}

/// Reads what a command prints on `stdout`. Returns the lines for people and
/// how it ended, when it told that.
fn read_output(
    stdout: impl std::io::Read,
    way: Way,
    say: &(dyn Fn(Said) + Sync)
) -> (Vec<String>, Option<Event>) {
    let mut printed = Vec::new();
    let mut end = None;
    each_line(stdout, |text| {
        let told = way.tells().then(|| progress::Line::parse(&text)).flatten();
        let Some(line) = told else {
            printed.push(text.clone());
            say(Said::Line(text));
            return;
        };
        match &line.event {
            // The next command, or Zoi after it updated itself.
            Event::Start { .. } => end = None,
            Event::End { .. } => end = Some(line.event.clone()),
            _ => {}
        }
        say(Said::Progress(line));
    });
    (printed, end)
}

/// Cancelling `child` by a signal.
#[cfg(unix)]
fn by_signal(child: &Child) -> Option<Means> {
    let id = i32::try_from(child.id()).ok()?;
    Some(Means::Signal(nix::unistd::Pid::from_raw(id)))
}

/// Windows has no signals; [`way`] never asks for one there.
#[cfg(not(unix))]
fn by_signal(_: &Child) -> Option<Means> {
    None
}

/// `error` with what Zoi told of it besides, if anything.
fn coded(
    known: Option<(Code, Details)>,
    error: anyhow::Error
) -> anyhow::Error {
    match known {
        Some((code, details)) => code.mark_with(error, details),
        None => error
    }
}

/// Runs one command that reads `input`, giving what it says to `say`.
/// Returns the lines it printed that are not warnings.
pub(crate) fn run_command(
    argv: &[String],
    input: Option<&str>,
    way: Way,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync)
) -> Result<Vec<String>> {
    let (program, arguments) = argv
        .split_first()
        .ok_or_else(|| anyhow!("there is nothing to run"))?;
    let mut command = Command::new(program);
    without_console(&mut command)
        .args(arguments)
        .env("NO_COLOR", "1")
        .stdin(if input.is_some() || way == Way::Line {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut stdout: Option<Box<dyn std::io::Read + Send>> = None;
    if way == Way::Percent {
        in_english(&mut command);
        #[cfg(unix)]
        {
            let (ours, theirs) = crate::terminal::open()?;
            command
                // One line after the other, as without a terminal.
                .env("FLATPAK_FANCY_OUTPUT", "0")
                .stdin(theirs.try_clone()?)
                .stdout(theirs);
            stdout = Some(Box::new(ours));
        }
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("{program} could not be started"))?;
    // It has the command's end of the terminal, which would stay open.
    drop(command);
    let mut stdin = child.stdin.take();
    if let Some(pipe) = child.stdout.take() {
        stdout = Some(Box::new(pipe));
    }
    let stderr = child.stderr.take();
    stopper.set(match way {
        Way::Printing | Way::Finding | Way::Checking | Way::Telling => None,
        Way::Signal | Way::Percent => by_signal(&child),
        Way::Line => stdin.take().map(Means::Line)
    });
    let cancellable =
        |now: bool| stopper.set(now.then(|| by_signal(&child)).flatten());
    // All are used at once: a full pipe would stop the command.
    let ((printed, end), errors) = std::thread::scope(|threads| {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            threads.spawn(move || {
                // It may stop before it has read everything.
                let _ = std::io::Write::write_all(&mut stdin, input.as_bytes());
            });
        }
        let printed = threads.spawn(|| {
            stdout
                .map(|stdout| {
                    if way == Way::Percent {
                        (read_flatpak(stdout, &cancellable, say), None)
                    } else {
                        read_output(stdout, way, say)
                    }
                })
                .unwrap_or_default()
        });
        let mut errors = String::new();
        if let Some(stderr) = stderr {
            each_line(stderr, |text| {
                errors.push_str(&text);
                errors.push('\n');
                say(Said::Line(text));
            });
        }
        (printed.join().unwrap_or_default(), errors)
    });
    // Once it was waited for, its number can be another program's.
    stopper.set(None);
    let status = child.wait()?;
    let answered = match way {
        Way::Finding => status.code() == Some(FOUND),
        Way::Checking => errors.contains(UNLIKE),
        _ => false
    };
    if status.success() || answered {
        return Ok(printed);
    }
    let known = match end {
        Some(Event::End {
            ok: false,
            changed: Changed::No | Changed::Undone,
            code: Some(Code::Cancelled),
            ..
        }) => return Err(Cancelled.into()),
        Some(Event::End {
            ok: false,
            code,
            message,
            files,
            advisories,
            ..
        }) => {
            let known = code.map(|code| (code, Details { files, advisories }));
            let message = message.unwrap_or_default();
            if !message.trim().is_empty() {
                return Err(coded(known, anyhow!("{}", message.trim())));
            }
            known
        }
        // It went on and failed: Flatpak says nothing when it is cancelled.
        None if way == Way::Percent && failure_in(&errors).is_some() => None,
        // Ended at once, before it changed anything.
        None if stopper.is_asked() => return Err(Cancelled.into()),
        _ => None
    };
    let refused = |why: &'static str| Code::Permission.mark(anyhow!(why));
    Err(match (program.as_str(), status.code()) {
        // Dismissed, or not allowed.
        ("pkexec", Some(126)) => refused("The password was not given."),
        ("pkexec", Some(127)) => {
            refused("You are not allowed to change this system.")
        }
        ("osascript", _) if errors.contains("(-128)") => {
            refused("The password was not given.")
        }
        // Another window ran it, which showed nothing.
        ("powershell", _) => anyhow!(
            "Windows did not allow it, or Zoi could not do it. Run the same \
             command in an administrator's terminal to see why."
        ),
        _ if way == Way::Percent => anyhow!("{}", flatpak_error(&errors)),
        _ => coded(known, anyhow!("{}", last_error(&errors)))
    })
}

/// Reads `reader` line by line, where a progress bar's carriage return ends
/// a line too, without colours.
fn each_line(reader: impl std::io::Read, mut line: impl FnMut(String)) {
    let mut reader = BufReader::new(reader.take(64 * 1024 * 1024));
    let mut bytes = Vec::new();
    while reader
        .read_until(b'\n', &mut bytes)
        .is_ok_and(|count| count > 0)
    {
        let text = String::from_utf8_lossy(&bytes);
        for part in text.split(['\r', '\n']) {
            let part = plain(part);
            if !part.trim().is_empty() {
                line(part);
            }
        }
        bytes.clear();
    }
}

/// `text` without terminal control sequences.
#[must_use]
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if !c.is_control() || c == '\t' {
                out.push(c);
            }
            continue;
        }
        // `ESC [ … letter`; any other sequence is one character long.
        if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() || c == '~' {
                    break;
                }
            }
        }
    }
    out.trim_end().to_string()
}

/// The lines of `text` that say something.
fn telling_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(plain)
        .filter(|l| !l.trim().is_empty())
        .collect()
}

/// The last of `lines`, for a command that failed without naming an error.
fn last_words(lines: &[String], whose: &str) -> String {
    let shown = lines.get(lines.len().saturating_sub(3)..);
    let text = shown.unwrap_or_default().join("\n");
    if text.trim().is_empty() {
        format!("{whose} stopped without saying why.")
    } else {
        text.trim().to_string()
    }
}

/// The error in what Zoi printed, without "Error:".
pub(crate) fn last_error(text: &str) -> String {
    let lines = telling_lines(text);
    let Some(start) = lines.iter().rposition(|l| l.starts_with("Error:"))
    else {
        return last_words(&lines, "Zoi");
    };
    let text = lines.get(start..).unwrap_or_default().join("\n");
    let text = text.strip_prefix("Error:").unwrap_or(&text).trim();
    if text.is_empty() {
        last_words(&[], "Zoi")
    } else {
        text.to_string()
    }
}

/// The last error Flatpak named in `text`. It writes `Error:` for one part
/// of several and `error:` when it ends, where it may only say that there
/// were some.
fn failure_in(text: &str) -> Option<String> {
    telling_lines(text)
        .iter()
        .filter_map(|line| {
            line.strip_prefix("error:")
                .or_else(|| line.strip_prefix("Error:"))
        })
        .map(str::trim)
        .rfind(|e| !e.is_empty() && *e != "There were one or more errors")
        .map(ToString::to_string)
}

/// The error in what Flatpak printed, without "error:".
pub(crate) fn flatpak_error(text: &str) -> String {
    failure_in(text)
        .unwrap_or_else(|| last_words(&telling_lines(text), "Flatpak"))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;

    use super::*;

    #[test]
    fn a_command_reads_what_it_is_given() {
        let argv = ["sh", "-c", "echo warning >&2; cat"].map(String::from);
        let printed = run_command(
            &argv,
            Some("one\ntwo\n"),
            Way::Printing,
            &Stopper::default(),
            &|_| {}
        );
        assert_eq!(printed.expect("runs"), ["one", "two"]);
    }

    /// What `argv` ends with when it is cancelled as soon as it says that it
    /// can be.
    #[cfg(unix)]
    fn cancelled(argv: &[String], way: Way) -> Result<Vec<String>> {
        let stopper = Stopper::default();
        run_command(argv, None, way, &stopper, &|said| {
            if let Said::Progress(progress::Line {
                event:
                    Event::Phase {
                        cancel: progress::Cancel::Now,
                        ..
                    },
                ..
            }) = said
            {
                stopper.stop();
            }
        })
    }

    /// A line of a made-up Zoi that says it can be cancelled.
    #[cfg(unix)]
    const CAN_CANCEL: &str =
        r#"echo '{"event":"phase","phase":"download","cancel":"now"}'"#;

    #[cfg(unix)]
    #[test]
    fn a_command_that_does_not_answer_is_ended() {
        let run = |script: &str, limit| {
            output_within(Command::new("sh").args(["-c", script]), limit)
        };
        let long = Duration::from_secs(30);
        let output = run("echo one; echo two >&2; exit 3", long).expect("runs");
        assert_eq!(output.stdout, b"one\n");
        assert_eq!(output.stderr, b"two\n");
        assert_eq!(output.status.code(), Some(3));
        // More than a pipe holds.
        let much = run("head -c 1000000 /dev/zero", long).expect("runs");
        assert_eq!(much.stdout.len(), 1_000_000);

        let before = Instant::now();
        for script in [
            "exec sleep 60",
            // It has closed its output, or left it to another.
            "exec >&- 2>&-; exec sleep 60",
            "sleep 60 & exit 0"
        ] {
            assert!(run(script, Duration::from_millis(200)).is_err());
        }
        assert!(before.elapsed() < Duration::from_secs(20));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_is_cancelled() {
        let script = format!("{CAN_CANCEL}; exec sleep 60");
        let argv = ["sh", "-c", &script].map(String::from);
        let error = cancelled(&argv, Way::Signal).expect_err("it stops");
        assert!(error.is::<Cancelled>(), "{error:#}");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_still_worked_is_not_cancelled() {
        let script = format!("trap '' TERM; {CAN_CANCEL}; sleep 0.2");
        let argv = ["sh", "-c", &script].map(String::from);
        assert!(cancelled(&argv, Way::Signal).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_command_of_root_is_cancelled_by_a_line() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let zoi = dir.path().join("zoi");
        let ran = dir.path().join("ran");
        // The sync and the update: each says so and takes a while when it is
        // the `$SLOW` one.
        let argv = |slow: &str, sync: &str| {
            let script = [
                "#!/bin/sh".to_string(),
                format!("echo \"$4\" >> '{}'", ran.display()),
                format!("[ \"$4\" = {slow} ] || exit 0"),
                CAN_CANCEL.to_string(),
                "exec sleep 60".to_string()
            ]
            .join("\n");
            fs::write(&zoi, script).expect("a program");
            fs::set_permissions(&zoi, fs::Permissions::from_mode(0o755))
                .expect("a program");
            let _ = fs::remove_file(&ran);
            let program = zoi.to_string_lossy().into_owned();
            [
                "sh",
                "-c",
                CANCELLABLE,
                "test",
                &program,
                sync,
                "--progress-fd",
                "1",
                "--yes",
                "update"
            ]
            .map(String::from)
        };
        let ran = || fs::read_to_string(&ran).expect("it ran");

        for (slow, sync, all) in [
            ("sync", "yes", "sync\n"),
            ("update", "yes", "sync\nupdate\n"),
            ("update", "no", "update\n")
        ] {
            let argv = argv(slow, sync);
            let error = cancelled(&argv, Way::Line).expect_err("it stops");
            assert!(error.is::<Cancelled>(), "{error:#}");
            assert_eq!(ran(), all);
        }
        let argv = argv("neither", "yes");
        assert!(cancelled(&argv, Way::Line).is_ok());
        assert_eq!(ran(), "sync\nupdate\n");
    }

    #[test]
    fn a_command_s_own_words_say_why_it_failed() {
        let end = concat!(
            r#"{"event":"end","ok":false,"changed":"no","#,
            r#""code":"no-space","message":"the disk is full"}"#
        );
        let script = format!("echo '{end}'; echo other >&2; exit 1");
        let argv = ["sh", "-c", &script].map(String::from);
        let said = Mutex::new(Vec::new());
        let error = run_command(
            &argv,
            None,
            Way::Telling,
            &Stopper::default(),
            &|line| said.lock().expect("lock").push(line)
        )
        .expect_err("it fails");
        assert_eq!(error.to_string(), "the disk is full");
        assert_eq!(Code::of(&error), Some(Code::NoSpace));
        let said = said.lock().expect("lock");
        assert!(said.contains(&Said::Line("other".to_string())), "{said:?}");
        assert!(
            said.iter().any(|s| matches!(s, Said::Progress(_))),
            "{said:?}"
        );
    }

    #[test]
    fn what_zoi_prints_is_read_without_colours() {
        let mut lines = Vec::new();
        each_line(
            &b"\x1b[1;34m::\x1b[0m Downloading\r10%\r20%\n\n  done\n"[..],
            |line| lines.push(line)
        );
        assert_eq!(lines, [":: Downloading", "10%", "20%", "  done"]);
        assert_eq!(
            last_error("warning\n\u{1b}[31mError:\u{1b}[0m no space\nleft\n"),
            "no space\nleft"
        );
        assert_eq!(last_error(""), "Zoi stopped without saying why.");
    }

    #[test]
    fn flatpak_s_progress_is_read() {
        let read = |text| {
            flatpak_progress(text).map(|line| match line.event {
                Event::Phase { cancel, .. } => {
                    (line.percent.unwrap_or_default(), cancel)
                }
                other => panic!("{other:?}")
            })
        };
        for (text, told) in [
            ("Installing…", Some((0, Cancel::Now))),
            ("Updating… ███  45%  1.2 MB/s", Some((45, Cancel::Now))),
            ("Installing 2/4…   0%", Some((25, Cancel::Now))),
            ("Installing 2/4… ███  97%", Some((49, Cancel::No))),
            ("Installing 4/4… ████ 100%", Some((100, Cancel::No))),
            ("Uninstalling 1/2…", Some((0, Cancel::No))),
            ("Installing 1/0…", None),
            ("Installing 0/2…", None),
            ("Looking for matches…", None),
            ("Installation complete.", None)
        ] {
            assert_eq!(read(text), told, "{text}");
        }
    }

    #[test]
    fn flatpak_s_error_is_the_one_that_says_something() {
        for (text, error) in [
            ("error: No remote refs found", "No remote refs found"),
            (
                "Warning: one\nError: No space left\nerror: There were one or \
                 more errors\n",
                "No space left"
            ),
            ("something\n", "something"),
            ("", "Flatpak stopped without saying why.")
        ] {
            assert_eq!(flatpak_error(text), error);
        }
    }

    #[test]
    fn a_failing_command_says_why() {
        let argv = ["sh", "-c", "echo one; echo 'Error: broken' >&2; exit 3"]
            .map(String::from);
        let lines = Mutex::new(Vec::new());
        let error = run_command(
            &argv,
            None,
            Way::Printing,
            &Stopper::default(),
            &|line| lines.lock().expect("lock").push(line)
        )
        .expect_err("it fails");
        assert_eq!(error.to_string(), "broken");
        assert_eq!(lines.lock().expect("lock").len(), 2);
    }
}
