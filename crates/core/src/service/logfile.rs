//! Showing the end of plain log files, for the managers without a journal.

use std::fs::{File, Metadata};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::printable;
use super::status::{LogLine, LogQuery};

/// How much of the end of a file is looked at.
const MAX_READ: u64 = 4 * 1024 * 1024;

/// How many lines are shown when nobody says.
const DEFAULT_LINES: u32 = 100;

/// Whether a line of the system log comes from the program `tag`
/// (`Dec 25 10:00:00 host sshd[12]: ...`).
pub(super) fn is_from(line: &str, tag: &str) -> bool {
    line.split_whitespace().any(|word| {
        word.strip_prefix(tag)
            .is_some_and(|rest| rest == ":" || rest.starts_with('['))
    })
}

/// What tells a file apart from another one at the same path: its device and
/// inode, elsewhere than on Unix when it was created.
#[cfg(unix)]
type Identity = (u64, u64);

/// What tells a file apart from another one at the same path: when it was
/// created. Windows gives a file the time of one that had its name seconds
/// before; that one is only noticed when it is shorter.
#[cfg(not(unix))]
type Identity = Option<std::time::SystemTime>;

/// The [`Identity`] of the file `metadata` is about.
#[cfg(unix)]
fn identity(metadata: &Metadata) -> Identity {
    use std::os::unix::fs::MetadataExt as _;
    (metadata.dev(), metadata.ino())
}

/// The [`Identity`] of the file `metadata` is about.
#[cfg(not(unix))]
fn identity(metadata: &Metadata) -> Identity {
    metadata.created().ok()
}

/// A log file that is read as it grows. It stays open: what a program still
/// writes to it after it was rotated is read too, and its inode is not given
/// to the file that takes its place.
struct Followed<'a> {
    /// Where it is.
    path: &'a Path,
    /// The file that was there last, if there was one.
    file: Option<File>,
    /// Up to where that one was read.
    offset: u64
}

impl<'a> Followed<'a> {
    /// The file at `path`, from its start. There may be none yet.
    ///
    /// # Errors
    ///
    /// Returns an error if there is one that cannot be opened.
    fn open(path: &'a Path) -> Result<Self> {
        let file = match File::open(path) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to read {}", path.display())
                });
            }
        };
        Ok(Self {
            path,
            file,
            offset: 0
        })
    }

    /// Reads the open file from the offset to its end.
    fn read(&mut self) -> Result<String> {
        let Some(file) = &mut self.file else {
            return Ok(String::new());
        };
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).with_context(|| {
            format!("Failed to read {}", self.path.display())
        })?;
        // A line still being written waits for the next round.
        let whole = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        self.offset += whole as u64;
        bytes.truncate(whole);
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The last `count` lines, those from `tag` if one is given. The file
    /// is read up to its end then.
    fn last(&mut self, count: usize, tag: Option<&str>) -> Result<Vec<String>> {
        let Some(file) = &mut self.file else {
            return Ok(Vec::new());
        };
        let start = file.metadata()?.len().saturating_sub(MAX_READ);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        let read = file.read_to_end(&mut bytes).with_context(|| {
            format!("Failed to read {}", self.path.display())
        })?;
        self.offset = start + read as u64;
        let mut lines: Vec<String> = String::from_utf8_lossy(&bytes)
            .lines()
            // The first one is cut off when the file is longer.
            .skip(usize::from(start > 0))
            .filter(|line| tag.is_none_or(|tag| is_from(line, tag)))
            .map(ToString::to_string)
            .collect();
        let skip = lines.len().saturating_sub(count);
        Ok(lines.split_off(skip))
    }

    /// The whole lines written since the last time, also when another file
    /// took the place of the one read so far.
    fn new_lines(&mut self) -> Result<Vec<String>> {
        if let Some(file) = &self.file
            && file.metadata()?.len() < self.offset
        {
            // Emptied, to be written anew.
            self.offset = 0;
        }
        let mut text = self.read()?;
        let known = match &self.file {
            Some(file) => Some(identity(&file.metadata()?)),
            None => None
        };
        // While there is none, the next one is still to come.
        let there = std::fs::metadata(self.path).ok();
        if there.is_some_and(|there| {
            known != Some(identity(&there)) || there.len() < self.offset
        }) {
            let next = Self::open(self.path)?;
            if next.file.is_some() {
                *self = next;
                text.push_str(&self.read()?);
            }
        }
        Ok(text.lines().map(ToString::to_string).collect())
    }
}

/// The last `count` lines of `files` together, or `None` if one of them
/// may not be read.
pub(super) fn last_lines(
    files: &[PathBuf],
    tag: Option<&str>,
    count: usize
) -> Option<Vec<String>> {
    let mut all = Vec::new();
    for file in files.iter().filter(|file| file.exists()) {
        all.extend(Followed::open(file).ok()?.last(count, tag).ok()?);
    }
    let skip = all.len().saturating_sub(count);
    Some(all.split_off(skip))
}

/// Lines whose time stays part of their text: every file writes it its own
/// way.
pub(super) fn without_time(lines: Vec<String>) -> Vec<LogLine> {
    lines
        .into_iter()
        .map(|message| LogLine {
            time: None,
            message
        })
        .collect()
}

/// One line as it is printed, as JSON if asked for. Anyone may have put it
/// into the log, so it must not control the terminal.
fn shown(line: &str, json: bool) -> String {
    if json {
        serde_json::json!({ "message": line }).to_string()
    } else {
        printable(line)
    }
}

/// Prints one line, as JSON if asked for.
fn print_line(line: &str, json: bool) -> Result<()> {
    writeln!(std::io::stdout().lock(), "{}", shown(line, json))?;
    Ok(())
}

/// Prints the end of `files`, only the lines from `tag` if one is given,
/// and goes on with new ones if the query says so.
pub(super) fn show(
    files: &[PathBuf],
    tag: Option<&str>,
    query: &LogQuery
) -> Result<()> {
    if query.since.is_some() || query.boot {
        bail!(
            "This service logs to a file, which has no --since and no --boot: \
             use --lines"
        );
    }
    let count = query.lines.unwrap_or(DEFAULT_LINES) as usize;
    let mut followed = Vec::new();
    for path in files {
        let mut file = Followed::open(path)?;
        if file.file.is_some() && files.len() > 1 && !query.json {
            println!("==> {} <==", path.display());
        }
        for line in &file.last(count, tag)? {
            print_line(line, query.json)?;
        }
        followed.push(file);
    }
    if !query.follow {
        return Ok(());
    }
    loop {
        std::thread::sleep(Duration::from_millis(500));
        for file in &mut followed {
            for line in file.new_lines()? {
                if tag.is_none_or(|tag| is_from(&line, tag)) {
                    print_line(&line, query.json)?;
                }
            }
        }
    }
}

/// The end of a log file.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_lines_of_a_program_are_found() {
        let dir = tempfile::tempdir().expect("dir");
        let log = dir.path().join("messages");
        std::fs::write(
            &log,
            "Dec 25 10:00:00 host sshd[12]: one\nDec 25 10:00:01 host \
             sshd-session[13]: other\nDec 25 10:00:02 host sshd: two\n"
        )
        .expect("log");
        let files = [log, dir.path().join("missing")];
        let lines = last_lines(&files, Some("sshd"), 5).expect("readable");
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| !line.contains("other")));
        let lines = last_lines(&files, None, 1).expect("readable");
        assert_eq!(lines, ["Dec 25 10:00:02 host sshd: two"]);
    }

    #[test]
    fn a_file_that_took_the_place_of_another_is_read_from_its_start() {
        let dir = tempfile::tempdir().expect("dir");
        let log = dir.path().join("log");
        let append = |path: &Path, text: &str| {
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .and_then(|mut file| file.write_all(text.as_bytes()))
                .expect("write");
        };
        append(&log, "one\ntwo\n");
        let mut followed = Followed::open(&log).expect("open");
        assert_eq!(followed.last(1, None).expect("read"), ["two"]);
        let mut new = || followed.new_lines().expect("read");
        assert_eq!(new(), Vec::<String>::new());

        append(&log, "three\nfo");
        assert_eq!(new(), ["three"], "the last line is not whole");
        append(&log, "ur\n");

        // Longer than the old one was, and the old one got a line more.
        let old = dir.path().join("log.1");
        std::fs::rename(&log, &old).expect("rotate");
        assert_eq!(new(), ["four"], "there is no new file yet");
        // Elsewhere a file made this soon looks like the one before.
        if cfg!(unix) {
            append(&old, "five\n");
            append(&log, &"a new line\n".repeat(9));
            let mut expected = vec!["five"];
            expected.extend(["a new line"; 9]);
            assert_eq!(new(), expected);
        }

        std::fs::write(&log, "again\n").expect("empty it");
        assert_eq!(new(), ["again"]);
    }

    #[test]
    fn a_log_cannot_control_the_terminal() {
        let line = "user \u{1b}]52;c;ZXZpbA==\u{7}\u{9b}2J\tin";
        assert_eq!(shown(line, false), "user ]52;c;ZXZpbA==2J\tin");
        let json: serde_json::Value =
            serde_json::from_str(&shown(line, true)).expect("json");
        assert_eq!(json.get("message").and_then(|m| m.as_str()), Some(line));
    }
}
