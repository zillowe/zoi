//! Which command changes packages, and who runs it: for the history, and for
//! those who wait for it.
//!
//! What may be secret in a command line (passwords, tokens, what a user's
//! own program is given) is not kept.

use std::sync::{PoisonError, RwLock};

use serde::{Deserialize, Serialize};

/// The environment variable in which `zoid` names the user it runs `zoi`
/// for. Only root's counts.
pub const ON_BEHALF_OF: &str = "ZOI_ON_BEHALF_OF";

/// The longest command line that is kept, in characters.
const MAX_LENGTH: usize = 400;

/// What stands for something that is not kept.
const HIDDEN: &str = "***";

/// Commands that run a program of the user's: what follows its name are the
/// arguments of that program.
const RUNS_PROGRAMS: [&str; 5] =
    ["exec", "run", "command-not-found", "dev", "shell"];

/// Parts of names whose values are secret.
const SECRET_NAMES: [&str; 8] = [
    "password",
    "passwd",
    "passphrase",
    "token",
    "secret",
    "credential",
    "api-key",
    "apikey"
];

/// A command and the user who runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invocation {
    /// The command line, without what may be secret.
    pub command: String,
    /// The user, also behind `sudo` or `zoid`.
    pub user: String
}

/// What `zoid` does now for a user, if this is `zoid`.
static GIVEN: RwLock<Option<Invocation>> = RwLock::new(None);

/// What is said about this process instead, until it is dropped.
#[must_use = "dropping it forgets the command"]
pub struct Given {
    /// What was said before.
    before: Option<Invocation>
}

impl Drop for Given {
    fn drop(&mut self) {
        set(self.before.take());
    }
}

/// Sets what [`current`] says; returns what was set before.
fn set(invocation: Option<Invocation>) -> Option<Invocation> {
    let mut given = GIVEN.write().unwrap_or_else(PoisonError::into_inner);
    std::mem::replace(&mut *given, invocation)
}

/// From now on this process works for `invocation`.
pub fn give(invocation: Invocation) -> Given {
    Given {
        before: set(Some(invocation))
    }
}

/// The command this process runs, and for whom.
#[must_use]
pub fn current() -> Invocation {
    let given = GIVEN.read().unwrap_or_else(PoisonError::into_inner).clone();
    given.unwrap_or_else(|| Invocation {
        command: describe(
            std::env::args_os().map(|arg| arg.to_string_lossy().into_owned())
        ),
        user: user()
    })
}

/// The name of the user with the ID `uid`, or the ID.
#[cfg(unix)]
#[must_use]
pub fn user_name(uid: u32) -> String {
    nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
        .ok()
        .flatten()
        .map_or_else(|| uid.to_string(), |user| user.name)
}

/// The user who runs this process: behind `sudo`, `doas`, `pkexec`, `su` or
/// `zoid`, the one who started that.
#[must_use]
pub fn user() -> String {
    #[cfg(unix)]
    {
        let uid = nix::unistd::geteuid().as_raw();
        if uid != 0 {
            return user_name(uid);
        }
        let named = |variable: &str| {
            std::env::var(variable)
                .ok()
                .map(|name| crate::screen::clean(&name))
                .filter(|name| !name.is_empty() && name != "root")
        };
        named(ON_BEHALF_OF)
            .or_else(|| named("SUDO_USER"))
            .or_else(|| named("DOAS_USER"))
            .or_else(|| {
                let uid = std::env::var("PKEXEC_UID").ok()?.parse().ok()?;
                Some(user_name(uid))
            })
            .or_else(login_user)
            .unwrap_or_else(|| user_name(0))
    }
    #[cfg(not(unix))]
    {
        std::env::var("USERNAME").unwrap_or_else(|_| "unknown".to_string())
    }
}

/// The user who logged in, where the kernel keeps that (`su` changes only
/// who a process runs as).
#[cfg(unix)]
fn login_user() -> Option<String> {
    let uid: u32 = std::fs::read_to_string("/proc/self/loginuid")
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (uid != u32::MAX && uid != 0).then(|| user_name(uid))
}

/// The command line `args` (the program first) as it is kept.
#[must_use]
pub fn describe(args: impl IntoIterator<Item = String>) -> String {
    let mut args = args.into_iter();
    let program = args.next().unwrap_or_default();
    let program = std::path::Path::new(&program)
        .file_name()
        .map_or_else(|| "zoi".into(), |name| name.to_string_lossy());
    let mut words = vec![quote(&program)];
    // Whether this is the name of what the user runs (after `exec`).
    let mut names_program = false;
    // How many words that are not options came: before the command there can
    // be the value of one.
    let mut plain = 0;
    while let Some(arg) = args.next() {
        // How zoid follows it: nothing anybody typed.
        if arg == "--progress-fd" {
            args.next();
            continue;
        }
        if arg.starts_with("--progress-fd=") {
            continue;
        }
        if arg == "--" {
            words.push("-- ...".to_string());
            break;
        }
        if let Some(name) = arg.strip_prefix('-') {
            words.push(hide_value(&arg));
            if is_secret(name) && !arg.contains('=') && args.next().is_some() {
                words.push(HIDDEN.to_string());
            }
            continue;
        }
        words.push(hide_value(&arg));
        if names_program {
            if args.next().is_some() {
                words.push("...".to_string());
            }
            break;
        }
        plain += 1;
        names_program = plain <= 2 && RUNS_PROGRAMS.contains(&arg.as_str());
    }
    shorten(&words.join(" "), MAX_LENGTH)
}

/// `line`, safe to print and at most `length` characters long. For one that
/// another user's Zoi says about itself.
#[must_use]
pub fn shorten(line: &str, length: usize) -> String {
    let line = crate::screen::clean(line);
    if line.chars().count() <= length {
        return line;
    }
    line.chars()
        .take(length.saturating_sub(3))
        .chain("...".chars())
        .collect()
}

/// Whether what is called `name` is secret.
fn is_secret(name: &str) -> bool {
    let name = name.to_lowercase().replace('_', "-");
    SECRET_NAMES.iter().any(|secret| name.contains(secret))
}

/// `arg` without the value of a secret (`--token=x`, `TOKEN=x`) and what may
/// be secret in a URL, quoted for a shell.
fn hide_value(arg: &str) -> String {
    if let Some((name, _)) = arg.split_once('=')
        && !name.contains("://")
        && is_secret(name)
    {
        return format!("{}={HIDDEN}", quote(name));
    }
    quote(&hide_in_url(arg))
}

/// `arg` without the user, password and query of a URL in it.
fn hide_in_url(arg: &str) -> String {
    let Some((scheme, rest)) = arg.split_once("://") else {
        return arg.to_string();
    };
    let rest = match rest.split_once('?') {
        Some((before, _)) => format!("{before}?{HIDDEN}"),
        None => rest.to_string()
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    match authority.rsplit_once('@') {
        Some((_, host)) => format!("{scheme}://{HIDDEN}@{host}{path}"),
        None => format!("{scheme}://{rest}")
    }
}

/// `word` as a shell takes it.
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_./:@#=+,%*?~^".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_string();
    }
    shlex::try_quote(word)
        .map_or_else(|_| HIDDEN.to_string(), std::borrow::Cow::into_owned)
}

#[cfg(test)]
mod tests {
    use super::{describe, shorten};

    /// The command line `words`, separated by spaces, as it is kept.
    fn kept(words: &str) -> String {
        describe(words.split(' ').map(str::to_string))
    }

    #[test]
    fn a_command_line_is_kept_as_typed() {
        assert_eq!(kept("/usr/bin/zoi update --all"), "zoi update --all");
        assert_eq!(
            kept("zoi install @core/vim:gtk #a@b/c -y"),
            "zoi install @core/vim:gtk #a@b/c -y"
        );
        assert_eq!(
            kept("zoi --progress-fd 1 uninstall vim"),
            "zoi uninstall vim"
        );
        let with_space = ["zoi", "install", "my file.zpa"].map(str::to_string);
        assert_eq!(describe(with_space), "zoi install 'my file.zpa'");
    }

    #[test]
    fn secrets_are_not_kept() {
        for (given, expected) in [
            (
                "zoi install https://me:pw@example.org/a.zpa?sig=abc",
                "zoi install https://***@example.org/a.zpa?***"
            ),
            (
                "zoi sync add https://token@example.org",
                "zoi sync add https://***@example.org"
            ),
            ("zoi install --token abc x", "zoi install --token *** x"),
            ("zoi install --api_key=abc x", "zoi install --api_key=*** x"),
            (
                "zoi install GITHUB_TOKEN=abc",
                "zoi install GITHUB_TOKEN=***"
            ),
            ("zoi exec vim -c secret", "zoi exec vim ..."),
            ("zoi exec vim", "zoi exec vim"),
            ("zoi --root /mnt exec vim a", "zoi --root /mnt exec vim ..."),
            ("zoi install x -- secret", "zoi install x -- ...")
        ] {
            assert_eq!(kept(given), expected);
        }
    }

    #[test]
    fn a_line_cannot_draw_on_the_terminal_of_others() {
        assert_eq!(shorten("a\x1b[2Jb\nc", 20), "ab c");
        assert_eq!(shorten("abcdefgh", 6), "abc...");
    }
}
