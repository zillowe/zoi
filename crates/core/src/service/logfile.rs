//! Showing the end of plain log files, for the managers without a journal.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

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

/// Reads what `path` holds from `offset` on; returns it and where it ends.
fn read_from(path: &Path, offset: u64) -> Result<(String, u64)> {
    let mut file = File::open(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    let read = file.read_to_end(&mut bytes)?;
    Ok((
        String::from_utf8_lossy(&bytes).into_owned(),
        offset + read as u64
    ))
}

/// The last lines of a file, those from `tag` if one is given, and where
/// the file ends.
fn last(
    path: &Path,
    count: usize,
    tag: Option<&str>
) -> Result<(Vec<String>, u64)> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("Failed to read {}", path.display()))?
        .len();
    let start = size.saturating_sub(MAX_READ);
    let (text, end) = read_from(path, start)?;
    let mut lines: Vec<String> = text
        .lines()
        // The first one is cut off when the file is longer.
        .skip(usize::from(start > 0))
        .filter(|line| tag.is_none_or(|tag| is_from(line, tag)))
        .map(ToString::to_string)
        .collect();
    let skip = lines.len().saturating_sub(count);
    Ok((lines.split_off(skip), end))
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
        all.extend(last(file, count, tag).ok()?.0);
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

/// Prints one line, as JSON if asked for.
fn print_line(line: &str, json: bool) -> Result<()> {
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::json!({ "message": line }))?;
    } else {
        writeln!(out, "{line}")?;
    }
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
    let mut ends = Vec::new();
    for file in files {
        if !file.exists() {
            ends.push((file, 0));
            continue;
        }
        if files.len() > 1 && !query.json {
            println!("==> {} <==", file.display());
        }
        let (lines, end) = last(file, count, tag)?;
        for line in &lines {
            print_line(line, query.json)?;
        }
        ends.push((file, end));
    }
    if !query.follow {
        return Ok(());
    }
    loop {
        std::thread::sleep(Duration::from_millis(500));
        for (file, end) in &mut ends {
            let Ok(meta) = std::fs::metadata(*file) else {
                continue;
            };
            // Shorter than before: a new file took its place.
            if meta.len() < *end {
                *end = 0;
            }
            if meta.len() == *end {
                continue;
            }
            let (text, _) = read_from(file, *end)?;
            // A line still being written waits for the next round.
            let whole = text.rfind('\n').map_or(0, |at| at + 1);
            let Some(text) = text.get(..whole) else {
                continue;
            };
            *end += whole as u64;
            for line in text.lines() {
                if tag.is_none_or(|tag| is_from(line, tag)) {
                    print_line(line, query.json)?;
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
}
