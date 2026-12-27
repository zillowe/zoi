//! The line that has a shell load the variables of `home.lua`.
//!
//! It goes into the shell's own startup file, below a mark, unless that is
//! one of the user's dotfiles: those may be in a repository, so Zoi only
//! says what to add there.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap_complete::Shell;
use zoi_core::shell_profile::{config_home, names, path_profile, process_env};
use zoi_core::utils::{get_current_shell, powershell_quote};
use zoi_system::home::env::{Places, quoted_path};
use zoi_system::home::record::ShellLine;
use zoi_system::plan::Change;

use crate::utils::{profile_block, remove_profile_block};

/// What is done with the startup files.
#[derive(Debug, Default)]
pub(crate) struct LinePlan {
    /// The files that get a line.
    add: BTreeMap<PathBuf, ShellLine>,
    /// The files that lose the line Zoi added.
    remove: BTreeMap<PathBuf, ShellLine>,
    /// Lines the user has to add.
    pub(crate) said: Vec<String>
}

/// The startup files of the user's shell, and of others that have one, with
/// the line each needs.
fn wanted_lines(home: &Path, places: &Places) -> Vec<(PathBuf, String)> {
    let posix = quoted_path(home, &places.posix);
    let posix = format!("[ -f {posix} ] && . {posix}");
    let own = get_current_shell();
    let mut lines = Vec::new();
    for shell in [Shell::Bash, Shell::Zsh] {
        if let Ok((file, _)) = path_profile(shell, home, &process_env, "")
            && (own == Some(shell) || file.exists())
        {
            lines.push((file, posix.clone()));
        }
    }
    let script = powershell_quote(&places.powershell.to_string_lossy());
    lines.extend(
        crate::cmd::shell::powershell_profiles()
            .unwrap_or_default()
            .into_iter()
            .filter(|file| own == Some(Shell::PowerShell) || file.exists())
            .map(|file| {
                (file, format!("if (Test-Path {script}) {{ . {script} }}"))
            })
    );
    lines
}

/// Whether `text`, of a startup file, loads the variables at `places`.
fn loads(text: &str, home: &Path, places: &Places) -> bool {
    // What our documentation told to add is `~/.config/zoi/env`, which is
    // not where they are on macOS.
    if cfg!(target_os = "macos")
        && !places.posix.starts_with(config_home(home, &process_env))
    {
        return names(text, "Support/zoi/env");
    }
    names(text, "zoi/env") || names(text, "zoi\\env")
}

/// Decides which startup files load the variables, of which there are any
/// when `needed`. `known` are the lines Zoi added before. `managed` gives
/// the text a file will have when it is one of the user's dotfiles.
pub(crate) fn plan(
    home: &Path,
    needed: bool,
    known: &BTreeMap<PathBuf, ShellLine>,
    managed: &dyn Fn(&Path) -> Option<String>
) -> Result<LinePlan> {
    let mut plan = LinePlan::default();
    let places = Places::new(home)?;
    let lines = if needed {
        wanted_lines(home, &places)
    } else {
        Vec::new()
    };
    for (file, old) in known {
        let stays = lines
            .iter()
            .any(|(wanted, line)| wanted == file && *line == old.line)
            // Its shell is not this one, but it is still used.
            || (needed && !lines.iter().any(|(wanted, _)| wanted == file));
        // In a dotfile there is no line of Zoi's, but in the file it took
        // the place of, which may come back.
        if !stays && managed(file).is_none() {
            plan.remove.insert(file.clone(), old.clone());
        }
    }
    for (file, line) in lines {
        let is_managed = managed(&file);
        let text = is_managed.clone().unwrap_or_else(|| {
            let bytes = fs::read(&file).unwrap_or_default();
            String::from_utf8_lossy(&bytes).into_owned()
        });
        if loads(&text, home, &places) && !plan.remove.contains_key(&file) {
            continue;
        }
        if is_managed.is_some() {
            plan.said.push(format!(
                "{} is one of your dotfiles, so Zoi does not change it. Add \
                 this line to it to have the variables: {line}",
                file.display()
            ));
            continue;
        }
        let created = known
            .get(&file)
            .map_or_else(|| !file.exists(), |old| old.created);
        plan.add.insert(file, ShellLine { line, created });
    }
    if needed && get_current_shell() == Some(Shell::Elvish) {
        let file = config_home(home, &process_env).join("elvish/rc.elv");
        let text = fs::read_to_string(&file).unwrap_or_default();
        if !loads(&text, home, &places) {
            plan.said.push(format!(
                "Add this line to {} to have the variables: eval (slurp < \
                 '{}')",
                file.display(),
                places.elvish.to_string_lossy().replace('\'', "''")
            ));
        }
    }
    Ok(plan)
}

impl LinePlan {
    /// What it does, for a person.
    pub(crate) fn changes(&self, home: &Path) -> Vec<Change> {
        let name = |file: &Path| zoi_system::home::files::key_of(home, file);
        let added = self.add.keys().map(|file| {
            Change::update(&format!(
                "{} (gets a line that loads the variables)",
                name(file)
            ))
        });
        let removed = self
            .remove
            .keys()
            .filter(|file| !self.add.contains_key(*file))
            .map(|file| {
                Change::update(&format!(
                    "{} (loses the line that loads the variables)",
                    name(file)
                ))
            });
        added.chain(removed).collect()
    }

    /// Puts the lines that may be Zoi's into `known`.
    pub(crate) fn announce(&self, known: &mut BTreeMap<PathBuf, ShellLine>) {
        for (file, line) in &self.add {
            // One that is to be replaced is still the one to find.
            known.entry(file.clone()).or_insert_with(|| line.clone());
        }
    }

    /// Changes the startup files, and `known` with them. Returns what
    /// failed.
    pub(crate) fn carry_out(
        &self,
        known: &mut BTreeMap<PathBuf, ShellLine>
    ) -> Vec<String> {
        let mut problems = Vec::new();
        for (file, line) in &self.remove {
            match remove_line(file, line, !self.add.contains_key(file)) {
                Ok(()) => {
                    known.remove(file);
                }
                Err(e) => problems.push(format!("{e:#}"))
            }
        }
        for (file, line) in &self.add {
            match add_line(file, &line.line) {
                Ok(()) => {
                    println!(
                        "A new terminal has the variables: {} loads them.",
                        file.display()
                    );
                    known.insert(file.clone(), line.clone());
                }
                Err(e) => problems.push(format!("{e:#}"))
            }
        }
        problems
    }
}

/// Removes the line Zoi added to `file`, and with `whole` the file, if Zoi
/// made it and nothing else is in it.
fn remove_line(file: &Path, line: &ShellLine, whole: bool) -> Result<()> {
    remove_profile_block(file, &line.line)
        .with_context(|| format!("changing {}", file.display()))?;
    if whole
        && line.created
        && !file.is_symlink()
        && file.metadata().is_ok_and(|meta| meta.len() == 0)
    {
        fs::remove_file(file)
            .with_context(|| format!("removing {}", file.display()))?;
    }
    Ok(())
}

/// Adds `line` at the end of `file`, below Zoi's mark. A link to it stays.
fn add_line(file: &Path, line: &str) -> Result<()> {
    let mut content = match fs::read(file) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading {}", file.display()));
        }
    };
    if content.starts_with(&[0xff, 0xfe]) || content.starts_with(&[0xfe, 0xff])
    {
        bail!(
            "{} is in UTF-16. Add this line to it to have the variables: \
             {line}",
            file.display()
        );
    }
    if !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    content.extend(profile_block(line).as_bytes());
    zoi_core::atomic::write(file, content, 0o644)
}
