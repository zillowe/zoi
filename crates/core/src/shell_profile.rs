//! The startup files of shells, where `PATH` is set.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use clap_complete::Shell;

/// The comment above a line Zoi adds to a shell's startup file, by which it
/// finds the line again.
pub const PROFILE_MARK: &str = "# Added by Zoi";

/// Escapes a string for use inside an Elvish double-quoted string literal.
///
/// Backslashes are escaped first so that escaping the double quotes
/// afterwards cannot produce double-escaped sequences.
fn elvish_quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Reads the environment variable `name` of this process.
#[must_use]
pub fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// The directory the variable `name` holds, when it is an absolute path.
fn dir_from_env(
    name: &str,
    env: &dyn Fn(&str) -> Option<OsString>
) -> Option<PathBuf> {
    env(name).map(PathBuf::from).filter(|dir| dir.is_absolute())
}

/// The directory programs keep their configuration in, on Unix:
/// `$XDG_CONFIG_HOME`, else `~/.config`. `env` reads environment variables.
#[must_use]
pub fn config_home(
    home: &Path,
    env: &dyn Fn(&str) -> Option<OsString>
) -> PathBuf {
    dir_from_env("XDG_CONFIG_HOME", env).unwrap_or_else(|| home.join(".config"))
}

/// PowerShell's profile on Unix, in the configuration directory.
pub const POWERSHELL_PROFILE: &str =
    "powershell/Microsoft.PowerShell_profile.ps1";

/// The startup file `shell` reads, and the line that puts `bin_dir` on its
/// `PATH`. `env` reads environment variables.
///
/// # Errors
///
/// Returns an error if Zoi does not know the shell's startup file.
pub fn path_profile(
    shell: Shell,
    home: &Path,
    env: &dyn Fn(&str) -> Option<OsString>,
    bin_dir: &str
) -> Result<(PathBuf, String)> {
    let export = format!("export PATH=\"{bin_dir}:$PATH\"");
    let (file, line) = match shell {
        Shell::Bash => {
            let name = if cfg!(target_os = "macos") {
                ".bash_profile"
            } else {
                ".bashrc"
            };
            (home.join(name), export)
        }
        Shell::Zsh => (
            dir_from_env("ZDOTDIR", env)
                .unwrap_or_else(|| home.to_path_buf())
                .join(".zshrc"),
            export
        ),
        Shell::Fish => (
            config_home(home, env).join("fish/config.fish"),
            format!("fish_add_path \"{bin_dir}\"")
        ),
        // Escaped, so the path is one string even with spaces, quotes or
        // backslashes in it.
        Shell::Elvish => (
            config_home(home, env).join("elvish/rc.elv"),
            format!("set paths = [ \"{}\" $paths... ]", elvish_quote(bin_dir))
        ),
        Shell::PowerShell => (
            config_home(home, env).join(POWERSHELL_PROFILE),
            format!(
                "$env:PATH = {} + [IO.Path]::PathSeparator + $env:PATH",
                crate::utils::powershell_quote(bin_dir)
            )
        ),
        _ => return Err(anyhow!("Setting PATH is not supported for {shell}."))
    };
    Ok((file, line))
}

/// Whether the user's shell finds the commands Zoi installs for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    /// The shell.
    pub shell: Shell,
    /// Whether it finds them, at the latest once it is started again.
    pub found: bool,
    /// Whether Zoi added the line that has it do so.
    pub by_zoi: bool
}

/// Whether the user's shell finds the commands in `bin_dir`, or `None` for a
/// shell Zoi cannot set up.
#[must_use]
pub fn finds_commands(home: &Path, bin_dir: &Path) -> Option<Found> {
    let shell = crate::utils::get_current_shell()?;
    let bin = bin_dir.to_string_lossy();
    let (profile, line) = path_profile(shell, home, &process_env, &bin).ok()?;
    let on_path = process_env("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| dir == bin_dir)
    });
    if cfg!(windows) {
        // The registry has it, for every shell.
        return Some(Found {
            shell,
            found: on_path,
            by_zoi: on_path
        });
    }
    let read = |file: &Path| {
        let bytes = std::fs::read(file).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let own = read(&profile);
    // A login shell's files count too: the desktop is one.
    let others = [".profile", ".bash_profile", ".zprofile", ".zshenv"]
        .map(|name| read(&home.join(name)));
    let short = bin_dir.strip_prefix(home).unwrap_or(bin_dir);
    let short = short.to_string_lossy();
    Some(Found {
        shell,
        found: on_path
            || names(&own, &short)
            || others.iter().any(|file| names(file, &short)),
        by_zoi: is_added(&own, &line)
    })
}

/// Whether a line of `profile` that is not a comment names `dir`.
#[must_use]
pub fn names(profile: &str, dir: &str) -> bool {
    profile
        .lines()
        .any(|line| !line.trim_start().starts_with('#') && line.contains(dir))
}

/// Whether `profile` has the `line` Zoi adds, below its mark.
fn is_added(profile: &str, line: &str) -> bool {
    let mut lines = profile.lines().map(str::trim);
    while let Some(current) = lines.next() {
        if current == PROFILE_MARK && lines.next() == Some(line) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The profile and lines for `shell` in `/home/u` with `vars` set.
    fn profile(shell: Shell, vars: &[(&str, &str)]) -> (PathBuf, String) {
        let env = |name: &str| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        };
        path_profile(shell, Path::new("/home/u"), &env, "/home/u/bin")
            .expect("a supported shell")
    }

    /// The file edited is the one read by the shell asked for, whatever
    /// shell Zoi runs in.
    #[cfg(unix)]
    #[test]
    fn path_goes_to_the_file_the_shell_reads() {
        let none: &[(&str, &str)] = &[];
        let zdotdir: &[(&str, &str)] = &[("ZDOTDIR", "/dots/zsh")];
        let xdg: &[(&str, &str)] = &[("XDG_CONFIG_HOME", "/dots")];
        for (shell, vars, file) in [
            (Shell::Zsh, none, "/home/u/.zshrc"),
            (Shell::Zsh, zdotdir, "/dots/zsh/.zshrc"),
            (Shell::Fish, none, "/home/u/.config/fish/config.fish"),
            (Shell::Fish, xdg, "/dots/fish/config.fish"),
            (Shell::Elvish, xdg, "/dots/elvish/rc.elv")
        ] {
            assert_eq!(profile(shell, vars).0, Path::new(file));
        }
    }

    /// Each shell gets a line in its own syntax.
    #[test]
    fn path_lines_use_the_shells_syntax() {
        for (shell, line) in [
            (Shell::Bash, "export PATH=\"/home/u/bin:$PATH\""),
            (Shell::Fish, "fish_add_path \"/home/u/bin\""),
            (Shell::PowerShell, "$env:PATH = '/home/u/bin' + ")
        ] {
            let (_, lines) = profile(shell, &[]);
            assert!(lines.contains(line), "{shell}: {lines}");
        }
    }

    #[test]
    fn a_directory_is_named_by_more_than_a_comment() {
        let line = "export PATH=\"/home/u/bin:$PATH\"";
        let ours = format!("alias a=b\n\n{PROFILE_MARK}\n{line}\n");
        assert!(names(&ours, "/home/u/bin") && is_added(&ours, line));
        // Fedora's own.
        let theirs = "PATH=\"$HOME/.local/bin:$HOME/bin:$PATH\"\n";
        assert!(names(theirs, ".local/bin"));
        assert!(!is_added(theirs, line));
        assert!(!names("# add ~/.local/bin to PATH\n", ".local/bin"));
        assert!(!is_added(&format!("{PROFILE_MARK}\nother\n"), line));
    }
}
