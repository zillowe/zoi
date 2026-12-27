//! The variables of `env({...})`, for every shell and for the programs the
//! desktop starts.
//!
//! Each gets a file of its own. All but the one for desktop programs hold
//! the decrypted secrets, so only their owner may read them. What a value
//! says is taken as it is: nothing in it is replaced.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap_complete::Shell;
use zoi_core::shell_profile::{config_home, process_env};
use zoi_core::utils::{get_current_shell, powershell_quote};

use super::files::{Want, key_of};

/// How each of the files starts, by which it is known as Zoi's.
pub(super) const HEADER: &str =
    "# Zoi Environment Variables\n# Generated from home.lua\n";

/// Variables of zsh itself that nothing can be assigned to, or no text.
const OWNED: &[&str] = &[
    "ARGC",
    "EGID",
    "EUID",
    "GID",
    "HISTCMD",
    "LINENO",
    "PPID",
    "TTYIDLE",
    "UID",
    "ZSH_EVAL_CONTEXT",
    "ZSH_SUBSHELL",
    "aliases",
    "argv",
    "builtins",
    "cdpath",
    "commands",
    "dis_aliases",
    "dis_builtins",
    "dis_functions",
    "dis_functions_source",
    "dis_galiases",
    "dis_patchars",
    "dis_reswords",
    "dis_saliases",
    "fignore",
    "fpath",
    "funcfiletrace",
    "funcsourcetrace",
    "funcstack",
    "functions",
    "functions_source",
    "functrace",
    "galiases",
    "history",
    "historywords",
    "jobdirs",
    "jobstates",
    "jobtexts",
    "keymaps",
    "mailpath",
    "manpath",
    "module_path",
    "modules",
    "nameddirs",
    "options",
    "parameters",
    "patchars",
    "path",
    "pipestatus",
    "psvar",
    "reswords",
    "saliases",
    "signals",
    "status",
    "termcap",
    "terminfo",
    "userdirs",
    "usergroups",
    "widgets",
    "zsh_eval_context",
    "zsh_scheduled_events"
];

/// Variables of zsh itself that are numbers.
const NUMBERS: &[&str] = &[
    "COLUMNS",
    "FUNCNEST",
    "HISTSIZE",
    "KEYTIMEOUT",
    "LINES",
    "LISTMAX",
    "MAILCHECK",
    "OPTIND",
    "RANDOM",
    "SAVEHIST",
    "SECONDS",
    "SHLVL",
    "TRY_BLOCK_ERROR",
    "TRY_BLOCK_INTERRUPT"
];

/// Whether a shell may refuse `value` for its own variable `name`. Without
/// care, zsh reads nothing more of a file then.
#[must_use]
pub fn is_refused(name: &str, value: &str) -> bool {
    OWNED.contains(&name)
        || (NUMBERS.contains(&name)
            && !value.is_empty()
            && value.parse::<i64>().is_err())
}

/// The files with the variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// For bash and zsh.
    pub posix: PathBuf,
    /// For fish.
    pub fish: PathBuf,
    /// What has fish load that by itself.
    fish_loader: PathBuf,
    /// For `PowerShell`.
    pub powershell: PathBuf,
    /// For Elvish.
    pub elvish: PathBuf,
    /// For the programs the desktop starts, which systemd reads.
    desktop: PathBuf
}

impl Places {
    /// Those in this user's configuration directories.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no configuration directory.
    pub fn new(home: &Path) -> Result<Self> {
        let own = zoi_core::utils::get_user_config_dir()?;
        let config = config_home(home, &process_env);
        Ok(Self {
            posix: own.join("env"),
            fish: own.join("env.fish"),
            fish_loader: config.join("fish/conf.d/zoi-env.fish"),
            powershell: own.join("env.ps1"),
            elvish: own.join("env.elv"),
            desktop: config.join("environment.d/60-zoi.conf")
        })
    }

    /// Their names in the record.
    #[must_use]
    pub fn keys(&self, home: &Path) -> BTreeSet<String> {
        [
            &self.posix,
            &self.fish,
            &self.fish_loader,
            &self.powershell,
            &self.elvish,
            &self.desktop
        ]
        .into_iter()
        .map(|path| key_of(home, path))
        .collect()
    }
}

/// Which files are needed besides the one for bash and zsh.
#[derive(Debug, Clone, Copy, Default)]
struct Used {
    /// Whether there is fish.
    fish: bool,
    /// Whether there is Elvish.
    elvish: bool,
    /// Whether systemd starts the desktop's programs.
    desktop: bool
}

impl Used {
    /// Those this user has: the shell they use, and others they have set up.
    fn here(home: &Path) -> Self {
        let config = config_home(home, &process_env);
        let has = |shell, dir: &str| {
            get_current_shell() == Some(shell) || config.join(dir).is_dir()
        };
        Self {
            fish: has(Shell::Fish, "fish"),
            elvish: has(Shell::Elvish, "elvish"),
            desktop: cfg!(target_os = "linux")
                && Path::new("/run/systemd/system").is_dir()
        }
    }
}

/// `value` in single quotes, for bash and zsh.
fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `value` in single quotes, for fish.
fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// `value` in quotes, for a file of `environment.d(5)`, where `$` starts a
/// variable also in quotes.
fn systemd_quote(value: &str) -> String {
    let value = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "$$");
    format!("\"{value}\"")
}

/// `path` for a double-quoted word of bash, zsh and fish, by `$HOME` when it
/// is in there, so that it is right also when the file is shared.
#[must_use]
pub fn quoted_path(home: &Path, path: &Path) -> String {
    let (start, rest) = match path.strip_prefix(home) {
        Ok(rest) => ("$HOME/", rest),
        Err(_) => ("", path)
    };
    let mut quoted = start.to_string();
    for c in rest.to_string_lossy().chars() {
        if matches!(c, '\\' | '"' | '$' | '`') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    format!("\"{quoted}\"")
}

/// The files for the variables `env`, by their names in the record, and
/// which variables are not set as their secret cannot be decrypted.
pub(super) fn wanted(
    env: &BTreeMap<&String, &String>,
    home: &Path
) -> Result<(BTreeMap<String, Want>, Vec<String>)> {
    let places = Places::new(home)?;
    Ok(wanted_for(env, home, &places, Used::here(home)))
}

/// [`wanted`] for the shells in `used`.
fn wanted_for(
    env: &BTreeMap<&String, &String>,
    home: &Path,
    places: &Places,
    used: Used
) -> (BTreeMap<String, Want>, Vec<String>) {
    let mut problems = Vec::new();
    // Each with whether it is a secret.
    let mut values: Vec<(&str, String, bool)> = Vec::new();
    for (key, value) in env {
        match crate::secret::decrypt_secret(value) {
            Ok(plain) => {
                values.push((key, plain, crate::secret::is_secret(value)));
            }
            Err(e) => {
                problems.push(format!("The variable {key} is not set: {e:#}"));
            }
        }
    }
    let text = |line: &dyn Fn(&str, &str) -> String| {
        let mut text = format!("{HEADER}\n");
        for (key, value, _) in &values {
            text.push_str(&line(key, value));
            text.push('\n');
        }
        text
    };
    let mut wanted = BTreeMap::new();
    let mut add = |path: &Path, text: String, private: bool| {
        wanted.insert(
            key_of(home, path),
            Want::File {
                content: text.into_bytes(),
                mode: 0o600,
                private,
                header: Some(HEADER)
            }
        );
    };
    add(
        &places.posix,
        text(&|key, value| {
            let line = format!("export {key}={}", posix_quote(value));
            if is_refused(key, value) {
                // An error in there ends only that.
                format!("eval {}", posix_quote(&line))
            } else {
                line
            }
        }),
        true
    );
    add(
        &places.powershell,
        text(&|key, value| format!("$env:{key} = {}", powershell_quote(value))),
        true
    );
    if used.fish {
        add(
            &places.fish,
            text(&|key, value| format!("set -gx {key} {}", fish_quote(value))),
            true
        );
        let path = quoted_path(home, &places.fish);
        add(
            &places.fish_loader,
            format!("{HEADER}\ntest -f {path}; and source {path}\n"),
            false
        );
    }
    if used.elvish {
        add(
            &places.elvish,
            text(&|key, value| {
                format!("set-env {key} '{}'", value.replace('\'', "''"))
            }),
            true
        );
    }
    // systemd takes no empty values.
    let shared: Vec<_> = values
        .iter()
        .filter(|(_, value, secret)| !secret && !value.is_empty())
        .collect();
    if used.desktop && !shared.is_empty() {
        let mut text = format!("{HEADER}\n");
        for (key, value, _) in shared {
            text += &[*key, "=", &systemd_quote(value), "\n"].concat();
        }
        add(&places.desktop, text, false);
    }
    (wanted, problems)
}

/// What the real shells read from the files.
#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;

    /// Values that need quoting.
    const VALUES: [(&str, &str); 5] = [
        ("PLAIN", "nvim"),
        ("QUOTES", "it's \"q\" `x` \\n \\' é"),
        ("DOLLAR", "$HOME ${HOME} $$ %h"),
        ("ROWS", "two\nlines\\"),
        ("zzz", "last")
    ];

    /// Values for variables of the shells themselves, which they may refuse.
    const REFUSED: [(&str, &str); 4] = [
        ("HISTSIZE", "1 x"),
        ("LINES", "two\nlines"),
        ("path", "a"),
        ("status", "b")
    ];

    /// The files for [`VALUES`] and [`REFUSED`], written below `home`.
    fn write(home: &Path) -> Places {
        let config = home.join(".config");
        let places = Places {
            posix: config.join("zoi/env"),
            fish: config.join("zoi/env.fish"),
            fish_loader: config.join("fish/conf.d/zoi-env.fish"),
            powershell: config.join("zoi/env.ps1"),
            elvish: config.join("zoi/env.elv"),
            desktop: config.join("environment.d/60-zoi.conf")
        };
        let values: Vec<(String, String)> = VALUES
            .iter()
            .chain(&REFUSED)
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let env = values.iter().map(|(k, v)| (k, v)).collect();
        let used = Used {
            fish: true,
            elvish: true,
            desktop: true
        };
        let (files, problems) = wanted_for(&env, home, &places, used);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(files.len(), 6);
        for (key, want) in files {
            let Want::File { content, .. } = want else {
                panic!("{key} is a link");
            };
            let path = home.join(key);
            fs::create_dir_all(path.parent().expect("folder")).expect("mkdir");
            fs::write(path, content).expect("write");
        }
        places
    }

    /// The variables after `script` in `shell`, or `None` without it.
    fn read(home: &Path, shell: &str, args: &[&str]) -> Option<String> {
        if !zoi_core::utils::command_exists(shell) {
            return None;
        }
        let output = Command::new(shell)
            .args(args)
            .env_clear()
            .env("HOME", home)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .output()
            .expect("the shell runs");
        Some(String::from_utf8(output.stdout).expect("text"))
    }

    #[test]
    fn every_shell_reads_the_same_values() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path();
        let places = write(home);
        let expected: String =
            VALUES.iter().flat_map(|(_, value)| [*value, "|"]).collect();
        let print = "printf '%s|' \"$PLAIN\" \"$QUOTES\" \"$DOLLAR\" \
                     \"$ROWS\" \"$zzz\"";
        let file = quoted_path(home, &places.posix);
        let script = format!("[ -f {file} ] && . {file}; {print}");
        for (shell, args) in [
            ("sh", vec!["-c", &script]),
            ("bash", vec!["--norc", "-c", &script]),
            ("zsh", vec!["-f", "-c", &script]),
            ("fish", vec!["-c", print])
        ] {
            if let Some(said) = read(home, shell, &args) {
                assert_eq!(said, expected, "{shell}");
            }
        }
    }

    /// systemd's own reader understands the file for desktop programs.
    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_reads_the_same_values() {
        let reader = Path::new(
            "/usr/lib/systemd/user-environment-generators/\
             30-systemd-environment-d-generator"
        );
        if !reader.exists() {
            return;
        }
        let dir = tempfile::tempdir().expect("temp dir");
        write(dir.path());
        let output = Command::new(reader)
            .env_clear()
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join(".config"))
            .output()
            .expect("the reader runs");
        let said = String::from_utf8(output.stdout).expect("text");
        for line in [
            "PLAIN=nvim",
            r#"QUOTES="it's \"q\" \`x\` \\n \\' é""#,
            r#"DOLLAR="\$HOME \${HOME} \$\$ %h""#,
            r#"ROWS="two\nlines\\""#
        ] {
            assert!(said.contains(line), "{line}: {said}");
        }
    }

    #[test]
    fn a_shells_own_variables_are_known() {
        for (name, value, refused) in [
            ("LINES", "two", true),
            ("LINES", "40", false),
            ("HISTSIZE", "", false),
            ("UID", "1", true),
            ("EDITOR", "nvim", false)
        ] {
            assert_eq!(is_refused(name, value), refused, "{name}={value}");
        }
    }

    #[test]
    fn a_path_is_quoted() {
        let home = Path::new("/home/a");
        let quoted = |path: &str| quoted_path(home, Path::new(path));
        assert_eq!(quoted("/home/a/.config/x"), "\"$HOME/.config/x\"");
        assert_eq!(quoted("/srv/a b/$x"), "\"/srv/a b/\\$x\"");
    }
}
