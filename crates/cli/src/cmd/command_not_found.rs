//! The shell's command-not-found handler: names the package that provides a
//! missing command, and offers to install it and run the command (as
//! Fedora's PackageKit-command-not-found does).
//!
//! The shells call it through their hooks (`crates/cli/shell/`):
//! `command_not_found_handle` (bash), `command_not_found_handler` (zsh),
//! `fish_command_not_found` (fish), `CommandNotFoundAction` (PowerShell) and
//! an `edit:after-command` hook (elvish, which has no handler of its own: it
//! reports the error itself, and the command is not run again after
//! installing, `--no-run`). The lookup reads only the synced
//! registries' databases: it never syncs or downloads, so a mistyped command
//! answers at once, offline too.

use std::io::{BufRead, IsTerminal, Write};
use std::process::Command;

use crate::pkg::{config, db};

/// The exit status of a command the shell could not find.
pub const NOT_FOUND: i32 = 127;

/// A package or sub-package that provides the missing command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// What `zoi install` takes: `@repo/name`, `@repo/name:sub`, with
    /// `#handle` in front for a registry other than the default one.
    pub spec: String,
    /// Its description.
    pub description: String
}

/// What the handler does when it finds providers, from
/// `ZOI_COMMAND_NOT_FOUND`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Offer to install the package (the default).
    Ask,
    /// Name the package, without offering to install it.
    List,
    /// Only say the command was not found.
    Off
}

impl Mode {
    /// The mode `ZOI_COMMAND_NOT_FOUND` names: `off` (or `0`, `no`,
    /// `false`), `list`, otherwise `ask`.
    #[must_use]
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value.map(str::to_ascii_lowercase).as_deref() {
            Some("off" | "0" | "no" | "false") => Self::Off,
            Some("list") => Self::List,
            _ => Self::Ask
        }
    }
}

/// The shell's own "command not found" message for `command`: what the
/// shell would have printed without a handler. `None` for elvish, which has
/// printed its error already when its hook runs.
#[must_use]
pub fn not_found_message(shell: &str, command: &str) -> Option<String> {
    Some(match shell {
        "bash" => format!("bash: {command}: command not found"),
        "zsh" => format!("zsh: command not found: {command}"),
        "fish" => format!("fish: Unknown command: {command}"),
        "powershell" | "pwsh" => format!(
            "{command}: The term '{command}' is not recognized as a name of a \
             cmdlet, function, script file, or executable program."
        ),
        "elvish" => return None,
        _ => format!("{command}: command not found")
    })
}

/// The packages among `entries` (each with its registry handle) that
/// provide `command`, the default registry's (`default_handle`) first and
/// then in the order of `repos` (the active repositories). A package whose
/// own row (its default sub-package) provides the command is named once,
/// without its sub-package rows, which repeat the default one's commands.
#[must_use]
pub fn providers(
    entries: &[(String, db::CommandEntry)],
    command: &str,
    default_handle: Option<&str>,
    repos: &[String]
) -> Vec<Provider> {
    let provides = |entry: &db::CommandEntry| {
        entry.bins.iter().any(|bin| {
            bin.rsplit('/').next().is_some_and(|name| name == command)
        })
    };
    let whole_package_matches = |handle: &str, entry: &db::CommandEntry| {
        entries.iter().any(|(h, other)| {
            h == handle
                && other.sub_package.is_none()
                && other.name == entry.name
                && other.repo == entry.repo
                && provides(other)
        })
    };

    let mut found: Vec<(usize, usize, Provider)> = Vec::new();
    for (handle, entry) in entries {
        if !provides(entry)
            || (entry.sub_package.is_some()
                && whole_package_matches(handle, entry))
        {
            continue;
        }
        let is_default = default_handle == Some(handle.as_str());
        let sub = entry
            .sub_package
            .as_ref()
            .map_or_else(String::new, |sub| format!(":{sub}"));
        let spec = if is_default {
            format!("@{}/{}{sub}", entry.repo, entry.name)
        } else {
            format!("#{handle}@{}/{}{sub}", entry.repo, entry.name)
        };
        if found.iter().any(|(_, _, p)| p.spec == spec) {
            continue;
        }
        let registry_rank = usize::from(!is_default);
        let repo_rank = repos
            .iter()
            .position(|repo| *repo == entry.repo)
            .unwrap_or(usize::MAX);
        found.push((
            registry_rank,
            repo_rank,
            Provider {
                spec,
                description: entry.description.clone()
            }
        ));
    }
    found.sort_by(|a, b| (a.0, a.1, &a.2.spec).cmp(&(b.0, b.1, &b.2.spec)));
    found.into_iter().map(|(_, _, provider)| provider).collect()
}

/// Whether `a` and `b` are one edit apart: a letter inserted, removed,
/// replaced, or two neighbouring letters swapped.
#[must_use]
pub fn one_edit_apart(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a == b {
        return false;
    }
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    match long.len() - short.len() {
        0 => {
            let differing: Vec<usize> =
                (0..a.len()).filter(|&i| a.get(i) != b.get(i)).collect();
            match differing.as_slice() {
                [_] => true,
                [i, j] => {
                    *j == i + 1
                        && a.get(*i) == b.get(*j)
                        && a.get(*j) == b.get(*i)
                }
                _ => false
            }
        }
        1 => {
            let first = (0..short.len())
                .find(|&i| short.get(i) != long.get(i))
                .unwrap_or(short.len());
            short.get(first..) == long.get(first + 1..)
        }
        _ => false
    }
}

/// Whether `candidate` is worth suggesting for the mistyped `command`: one
/// edit away (see [`one_edit_apart`]), and for names of three letters or
/// fewer, where any one edit reaches dozens of commands, only two letters
/// swapped (`sl` for `ls`).
#[must_use]
pub fn is_similar(command: &str, candidate: &str) -> bool {
    if command.chars().count() <= 3 {
        let mut a: Vec<char> = command.chars().collect();
        let b: Vec<char> = candidate.chars().collect();
        if a.len() != b.len() || a == b {
            return false;
        }
        return (1..a.len()).any(|i| {
            a.swap(i - 1, i);
            let same = a == b;
            a.swap(i - 1, i);
            same
        });
    }
    one_edit_apart(command, candidate)
}

/// The commands on `PATH` similar to `command` (see [`is_similar`]),
/// sorted, at most five.
fn similar_installed_commands(command: &str) -> Vec<String> {
    let Some(path) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    let mut similar = std::collections::BTreeSet::new();
    for dir in std::env::split_paths(&path) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if is_similar(command, name) && is_executable(&entry.path()) {
                similar.insert(name.to_string());
            }
        }
    }
    similar.into_iter().take(5).collect()
}

/// Whether `path` is an executable file.
fn is_executable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// The providers of `command` in the configured registries' databases.
/// Missing or unreadable databases (never synced) count as no providers.
fn lookup(command: &str) -> Vec<Provider> {
    let Ok(config) = config::read_config() else {
        return Vec::new();
    };
    let default_handle =
        config.default_registry.as_ref().map(|r| r.handle.clone());
    let mut handles: Vec<String> = default_handle.iter().cloned().collect();
    for registry in &config.added_registries {
        if !handles.contains(&registry.handle) {
            handles.push(registry.handle.clone());
        }
    }
    let mut entries = Vec::new();
    for handle in handles.into_iter().filter(|h| !h.is_empty()) {
        if let Ok(found) = db::get_command_entries(&handle) {
            entries.extend(found.into_iter().map(|e| (handle.clone(), e)));
        }
    }
    providers(&entries, command, default_handle.as_deref(), &config.repos)
}

/// Asks `question` on the terminal; `true` for an answer starting with `y`.
fn confirm(question: &str) -> bool {
    eprint!("{question} [N/y] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    answer.trim().to_ascii_lowercase().starts_with('y')
}

/// The command just installed. The shell's handler marks its own call to Zoi
/// with a variable; a shell started by the command (`tmux`) must not see it,
/// or its handler would stay off.
fn installed_command(command: &str, args: &[String]) -> Command {
    let mut installed = Command::new(command);
    installed
        .args(args)
        .env_remove("ZOI_COMMAND_NOT_FOUND_RUNNING");
    installed
}

/// Installs `spec` with this Zoi (which asks for root itself when the
/// package installs system-wide), then runs `command` with `args` (unless
/// `no_run`). Returns the exit status to leave with.
fn install_and_run(
    spec: &str,
    command: &str,
    args: &[String],
    no_run: bool
) -> i32 {
    let installed = std::env::current_exe()
        .ok()
        .and_then(|zoi| {
            Command::new(zoi).arg("install").arg(spec).status().ok()
        })
        .is_some_and(|status| status.success());
    if !installed {
        return NOT_FOUND;
    }
    if no_run {
        eprintln!("Run '{command}' again.");
        return 0;
    }
    match installed_command(command, args).status() {
        Ok(status) => super::shell::exit_code_of(status),
        Err(_) => NOT_FOUND
    }
}

/// Handles a command the shell could not find: `shell` is the shell asking
/// (for its message), `command` the missing command and `args` its
/// arguments; `no_run` installs without running the command afterwards.
/// Exits the process with the status the shell should leave the command
/// with: 127, or the command's own status once installed and run.
pub fn run(shell: &str, command: &str, args: &[String], no_run: bool) -> ! {
    let code = handle(shell, command, args, no_run);
    zoi_telemetry::shutdown_sentry();
    std::process::exit(code);
}

/// Prints the shell's message (`None` when the shell printed its own),
/// ending in `...` when `lines` follow, then `lines`.
fn report(message: Option<&str>, lines: &[String]) {
    if let Some(message) = message {
        if lines.is_empty() {
            eprintln!("{message}");
        } else {
            eprintln!("{message}...");
        }
    }
    for line in lines {
        eprintln!("{line}");
    }
}

/// The work of [`run`], returning the exit status.
fn handle(shell: &str, command: &str, args: &[String], no_run: bool) -> i32 {
    let message = not_found_message(shell, command);
    let message = message.as_deref();
    let mode = Mode::from_env_value(
        std::env::var("ZOI_COMMAND_NOT_FOUND").ok().as_deref()
    );
    // Paths are not looked up: the shell runs them itself.
    if mode == Mode::Off || command.is_empty() || command.contains('/') {
        report(message, &[]);
        return NOT_FOUND;
    }

    let found = lookup(command);
    match found.as_slice() {
        [] => {
            let mut lines = Vec::new();
            match similar_installed_commands(command).as_slice() {
                [] => {}
                [one] => lines.push(format!("Similar command is: '{one}'")),
                many => {
                    lines.push("Similar commands are:".to_string());
                    lines.extend(many.iter().map(|name| format!("'{name}'")));
                }
            }
            report(message, &lines);
            NOT_FOUND
        }
        [provider] => {
            let interactive = std::io::stdin().is_terminal()
                && std::io::stderr().is_terminal();
            if mode == Mode::Ask && interactive {
                if let Some(message) = message {
                    eprintln!("{message}...");
                }
                if confirm(&format!(
                    "Install package '{}' to provide command '{command}'?",
                    provider.spec
                )) {
                    return install_and_run(
                        &provider.spec,
                        command,
                        args,
                        no_run
                    );
                }
            } else {
                report(
                    message,
                    &[format!(
                        "The package '{}' provides it: zoi install {}",
                        provider.spec, provider.spec
                    )]
                );
            }
            NOT_FOUND
        }
        many => {
            let mut lines =
                vec!["Packages providing this command are:".to_string()];
            lines.extend(many.iter().map(|p| format!("'{}'", p.spec)));
            report(message, &lines);
            NOT_FOUND
        }
    }
}

#[cfg(test)]
mod tests {
    use super::installed_command;

    /// The handler works in a shell started by the installed command.
    #[test]
    fn the_handler_mark_is_not_passed_on() {
        let command = installed_command("tmux", &[]);
        assert!(command.get_envs().any(|(key, value)| {
            key == "ZOI_COMMAND_NOT_FOUND_RUNNING" && value.is_none()
        }));
    }
}
