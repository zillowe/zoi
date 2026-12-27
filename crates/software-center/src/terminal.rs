//! A terminal of our own for Flatpak, which asks its questions only in one.
//!
//! `-y` would answer them too, but Flatpak takes it to mean that nobody is
//! there: it then does not let polkit ask for a password either, and what
//! needs one is refused.

use std::fs::File;
use std::io::{self, Read, Write as _};
use std::os::fd::OwnedFd;

use anyhow::{Context as _, Result};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use nix::pty::{Winsize, openpty};
use nix::sys::termios::{
    LocalFlags, OutputFlags, SetArg, tcgetattr, tcsetattr
};

/// What ends the input in a terminal, for a question nobody can answer here.
const NOTHING: &str = "\u{4}";

/// What the questions start with that nobody here agreed to: a browser to log
/// in with, and the remotes that a file names. Those are asked about in the
/// window, one by one, before Flatpak is started.
const REFUSED: [&str; 3] = [
    "Open browser?",
    "Configure this as new remote",
    "Should the remote be kept for future installations?"
];

/// What to answer when what was printed last is `line`: yes to whatever can
/// be asked, as all of it was shown and agreed to before, but for what is
/// [`REFUSED`].
fn answer(line: &[u8]) -> Option<&'static str> {
    let line = String::from_utf8_lossy(line);
    if line.ends_with("[Y/n]: ") || line.ends_with("[y/n]: ") {
        let is_refused = REFUSED.iter().any(|start| line.starts_with(start));
        return Some(if is_refused { "n\n" } else { "y\n" });
    }
    // One of several, where 0 is none.
    if line.ends_with("]: ") && line.contains(" [0-") {
        return Some("1\n");
    }
    matches!(line.as_ref(), "User: " | "Password: ").then_some(NOTHING)
}

/// Reads what is printed in the terminal, and answers what is asked there.
/// The answers are read too, as they would be seen in a terminal.
#[derive(Debug)]
pub(crate) struct Answering {
    /// Our end of the terminal.
    ours: File,
    /// The line that has not ended yet.
    line: Vec<u8>,
    /// What was answered, to be read next.
    answered: &'static [u8]
}

impl Read for Answering {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.answered.is_empty() {
            return self.answered.read(buf);
        }
        let count = match self.ours.read(buf) {
            // Linux says so when nobody has the other end any more.
            Err(e) if e.raw_os_error() == Some(Errno::EIO as i32) => 0,
            read => read?
        };
        for byte in buf.iter().take(count) {
            if matches!(byte, b'\n' | b'\r') {
                self.line.clear();
            } else {
                self.line.push(*byte);
            }
        }
        if let Some(answer) = answer(&self.line) {
            // It may have ended just now.
            let _ = self.ours.write_all(answer.as_bytes());
            self.line.clear();
            self.answered = if answer == NOTHING {
                b"\n"
            } else {
                answer.as_bytes()
            };
        }
        Ok(count)
    }
}

/// A new terminal: our end, and the one for a command. It does not become
/// the one the command is controlled by, so nothing else is asked there.
pub(crate) fn open() -> Result<(Answering, OwnedFd)> {
    let size = Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0
    };
    let ends = openpty(&size, None).context("There is no terminal")?;
    // Another command that starts meanwhile must not keep it open.
    for end in [&ends.master, &ends.slave] {
        fcntl(end, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    }
    // It prints what the command prints, and nothing else.
    let mut settings = tcgetattr(&ends.slave)?;
    settings.local_flags.remove(LocalFlags::ECHO);
    settings.output_flags.remove(OutputFlags::OPOST);
    tcsetattr(&ends.slave, SetArg::TCSANOW, &settings)?;
    let ours = Answering {
        ours: File::from(ends.master),
        line: Vec::new(),
        answered: b""
    };
    Ok((ours, ends.slave))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// What the shell `script` prints in a terminal.
    fn printed(script: &str) -> String {
        let (mut ours, theirs) = open().expect("a terminal");
        let mut command = Command::new("sh");
        command
            .args(["-c", script])
            .stdin(theirs.try_clone().expect("the same"))
            .stdout(theirs);
        let mut child = command.spawn().expect("a shell");
        drop(command);
        let mut text = String::new();
        ours.read_to_string(&mut text).expect("text");
        child.wait().expect("it ends");
        text
    }

    #[test]
    fn questions_are_answered_as_they_come() {
        assert_eq!(
            printed(
                "[ -t 0 ] && [ -t 1 ] || exit; echo Hello; printf 'Proceed? \
                 [Y/n]: '; read -r a; printf 'Which (0 to abort)? [0-3]: '; \
                 read -r b; printf 'Really [y'; sleep 0.1; printf '/n]: '; \
                 read -r c; echo \"$a $b $c\""
            ),
            "Hello\nProceed? [Y/n]: y\nWhich (0 to abort)? [0-3]: 1\nReally \
             [y/n]: y\ny 1 y\n"
        );
    }

    #[test]
    fn nobody_logs_in_there() {
        assert_eq!(
            printed("printf 'User: '; read -r name || echo \"none$name\""),
            "User: \nnone\n"
        );
    }

    #[test]
    fn what_was_not_agreed_to_is_refused() {
        for question in [
            "Open browser? [Y/n]: ",
            "Configure this as new remote 'flathub' [Y/n]: ",
            "Should the remote be kept for future installations? [Y/n]: "
        ] {
            assert_eq!(answer(question.as_bytes()), Some("n\n"), "{question}");
        }
    }

    #[test]
    fn what_is_no_question_is_not_answered() {
        for line in ["Installing 1/2…", "Fetching: ", "a [1-2] b", ""] {
            assert_eq!(answer(line.as_bytes()), None, "{line}");
        }
    }
}
