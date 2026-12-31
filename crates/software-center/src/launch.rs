//! Starts an installed application.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};

use crate::model::Launch;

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

/// The desktop entries there are, in lower case and without their ending.
#[cfg(target_os = "linux")]
pub(crate) fn entries() -> std::collections::HashSet<String> {
    directories()
        .into_iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            name.strip_suffix(".desktop").map(str::to_lowercase)
        })
        .collect()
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

/// Whether a desktop entry is not one to open: hidden from menus, or for a
/// program that needs a terminal.
pub(crate) fn is_hidden(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .take_while(|l| !l.starts_with("[Desktop Action"))
        .filter_map(|l| l.split_once('='))
        .any(|(key, value)| {
            matches!(key.trim(), "Terminal" | "NoDisplay" | "Hidden")
                && value.trim() == "true"
        })
}

/// What a desktop entry has for `key`, not translated.
pub(crate) fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .map(str::trim)
        .skip_while(|line| *line != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == key)
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

/// The program `name` on `PATH`.
fn program(name: &str) -> Option<PathBuf> {
    if name.contains(['/', '\\']) {
        return None;
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| [dir.join(name), dir.join(format!("{name}.exe"))])
        .find(|path| path.is_file())
}

/// Whether the application can be started from here.
#[must_use]
pub fn is_ready(launch: &Launch) -> bool {
    match launch {
        Launch::Entry(id) => entry(id)
            .and_then(|path| std::fs::read_to_string(path).ok())
            .is_some_and(|text| !is_hidden(&text)),
        Launch::Bundle(path) => path.is_dir(),
        Launch::Program(name) => program(name).is_some(),
        Launch::Flatpak { program, .. } => program.is_file()
    }
}

/// What to run to start the application.
fn words(launch: &Launch) -> Result<Vec<OsString>> {
    Ok(match launch {
        Launch::Entry(id) => {
            let Some(path) = entry(id) else {
                bail!("{id} is not in the application menu.");
            };
            command(&std::fs::read_to_string(&path)?)
                .with_context(|| format!("{} has no command", path.display()))?
                .into_iter()
                .map(OsString::from)
                .collect()
        }
        Launch::Bundle(path) => vec!["/usr/bin/open".into(), path.into()],
        Launch::Program(name) => {
            let Some(path) = program(name) else {
                bail!("{name} is not on PATH.");
            };
            vec![path.into()]
        }
        Launch::Flatpak {
            program,
            installation,
            reference
        } => vec![
            program.into(),
            "run".into(),
            installation.option().into(),
            format!("--arch={}", reference.arch).into(),
            format!("--branch={}", reference.branch).into(),
            reference.id.clone().into(),
        ]
    })
}

/// Starts the application, on its own.
///
/// # Errors
///
/// Returns an error if it is not installed or does not start.
pub fn launch(launch: &Launch) -> Result<()> {
    let words = words(launch)?;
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
    let mut child = command.spawn().with_context(|| {
        format!("{} could not be started", program.display())
    })?;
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
    fn a_program_for_the_terminal_is_told_apart() {
        assert!(is_hidden("[Desktop Entry]\nExec=top\nTerminal=true\n"));
        assert!(!is_hidden(
            "[Desktop Entry]\nExec=a\nTerminal=false\n\n[Desktop Action \
             b]\nTerminal=true\n"
        ));
    }

    #[test]
    fn a_bundle_is_opened_by_the_system() {
        let bundle = Launch::Bundle("/Applications/Draw.app".into());
        assert_eq!(
            words(&bundle).expect("words"),
            ["/usr/bin/open", "/Applications/Draw.app"].map(OsString::from)
        );
        assert!(words(&Launch::Program("../draw".into())).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_flatpak_is_started_as_the_copy_it_is() {
        let flatpak = Launch::Flatpak {
            program: "/usr/bin/flatpak".into(),
            installation: crate::flatpak::Installation::User,
            reference: crate::flatpak::Ref::parse(
                "app/org.example.Draw/x86_64/beta"
            )
            .expect("a ref")
        };
        assert_eq!(
            words(&flatpak).expect("words"),
            [
                "/usr/bin/flatpak",
                "run",
                "--user",
                "--arch=x86_64",
                "--branch=beta",
                "org.example.Draw"
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn an_entry_says_its_name() {
        let entry = "[Desktop Entry]\nName[de]=Malen\nName = \
                     Draw\nIcon=\n[Desktop Action new]\nName=New\nComment=No\n";
        assert_eq!(value(entry, "Name"), Some("Draw"));
        assert_eq!(value(entry, "Icon"), None);
        assert_eq!(value(entry, "Comment"), None);
        assert_eq!(value("", "Name"), None);
    }

    #[test]
    fn an_id_cannot_leave_the_menu() {
        assert_eq!(entry("../../etc/passwd"), None);
    }
}
