//! Starts an installed application by its desktop entry.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};

/// Where desktop entries are.
fn directories() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| Path::new(&home).join(".local/share"))
        });
    let shared = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    home.into_iter()
        .chain(std::env::split_paths(&shared))
        .map(|dir| dir.join("applications"))
        .collect()
}

/// The desktop entry `id` (`org.kde.okular.desktop`), if it is installed.
#[must_use]
pub fn entry(id: &str) -> Option<PathBuf> {
    if id.contains('/') {
        return None;
    }
    directories()
        .into_iter()
        .map(|dir| dir.join(id))
        .find(|path| path.is_file())
}

/// The command in a desktop entry, without the places for files.
#[must_use]
pub fn command(text: &str) -> Option<Vec<String>> {
    let mut main = false;
    let mut exec = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            main = line == "[Desktop Entry]";
        } else if main
            && let Some(value) = line
                .strip_prefix("Exec")
                .map(str::trim_start)
                .and_then(|l| l.strip_prefix('='))
        {
            exec = Some(value.trim());
            break;
        }
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = exec?.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => word.extend(chars.next()),
            ' ' | '\t' if !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                }
                started = false;
            }
            // `%%` is a percent sign; `%u` and the like stand for files.
            '%' => {
                if let Some('%') = chars.next() {
                    word.push('%');
                    started = true;
                }
            }
            _ => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    (!words.is_empty()).then_some(words)
}

/// Starts the application `id`, on its own.
///
/// # Errors
///
/// Returns an error if it is not installed or does not start.
pub fn launch(id: &str) -> Result<()> {
    let Some(path) = entry(id) else {
        bail!("{id} is not in the application menu.");
    };
    let words = command(&std::fs::read_to_string(&path)?)
        .with_context(|| format!("{} has no command", path.display()))?;
    let (program, args) = words.split_first().context("no command")?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // It must not end with this window.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .with_context(|| format!("{program} could not be started"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_loses_its_places_for_files() {
        let entry = "[Desktop Entry]\nName=Draw\nExec=draw --name \"My file\" \
                     --at 50%% %U\n\n[Desktop Action new]\nExec=draw --new\n";
        assert_eq!(
            command(entry),
            Some(
                ["draw", "--name", "My file", "--at", "50%"]
                    .map(String::from)
                    .to_vec()
            )
        );
        assert_eq!(command("[Desktop Entry]\nName=None\n"), None);
    }

    #[test]
    fn an_id_cannot_leave_the_menu() {
        assert_eq!(entry("../../etc/passwd"), None);
    }
}
