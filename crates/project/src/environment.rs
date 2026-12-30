use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Result, anyhow};
use clap_complete::Shell;
use colored::Colorize;
use dialoguer::Select;
use dialoguer::theme::ColorfulTheme;
use zoi_core::utils;

use super::{config, executor};

/// Sets up a project environment by running its specified commands.
///
/// If `env_alias` is provided, it tries to find and setup that specific
/// environment. Otherwise, it prompts the user to choose an environment
/// interactively.
///
/// # Errors
///
/// Returns an error if no environments are defined, the specified environment
/// is not found, if package checks fail, or if executing setup commands fails.
pub fn setup(
    env_alias: Option<&str>,
    config: &config::ProjectConfig
) -> Result<()> {
    if config.environments.is_empty() {
        return Err(anyhow!("No environments defined in zoi.lua"));
    }

    let env_to_setup = if let Some(alias) = env_alias {
        config
            .environments
            .iter()
            .find(|e| e.cmd == alias)
            .ok_or_else(|| {
                anyhow!("Environment '{alias}' not found in zoi.lua")
            })?
            .clone()
    } else {
        let selections: Vec<&str> = config
            .environments
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        let selection = Select::with_theme(&ColorfulTheme::default())
            .with_prompt("Choose an environment to set up")
            .items(&selections)
            .default(0)
            .interact_opt()?
            .ok_or(anyhow!("No environment chosen."))?;

        config
            .environments
            .get(selection)
            .cloned()
            .ok_or_else(|| anyhow!("Invalid selection"))?
    };

    println!(
        "\n{} Setting up environment: {}...",
        "::".bold().blue(),
        env_to_setup.name.bold()
    );

    // The project's own packages count as installed.
    let mut check_env = HashMap::new();
    add_project_path(&zoi_core::utils::current_dir()?, config, &mut check_env);
    check_packages(config, &check_env)?;

    let platform = utils::get_platform()?;

    let run_cmds = match &env_to_setup.run {
        config::PlatformOrStringVec::StringVec(v) => v.clone(),
        config::PlatformOrStringVec::Platform(p) => p
            .get(&platform)
            .or_else(|| p.get("default"))
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "No commands found for platform '{platform}' and no \
                     default specified"
                )
            })?
    };

    let mut env_vars = match &env_to_setup.env {
        config::PlatformOrEnvMap::EnvMap(m) => m.clone(),
        config::PlatformOrEnvMap::Platform(p) => p
            .get(&platform)
            .or_else(|| p.get("default"))
            .cloned()
            .unwrap_or_default()
    };
    add_project_path(&zoi_core::utils::current_dir()?, config, &mut env_vars);

    for cmd_str in &run_cmds {
        executor::run_shell_command(cmd_str, &env_vars)?;
    }

    Ok(())
}

/// The project's `bin` directory (`.zoi/pkgs/bin` under `root`) when the
/// project keeps its packages local and the directory exists: what the
/// shell hook puts on `PATH`.
pub fn project_bin_dir(
    root: &Path,
    config: &config::ProjectConfig
) -> Option<PathBuf> {
    let bin_dir = root.join(".zoi").join("pkgs").join("bin");
    (config.config.local && bin_dir.is_dir()).then_some(bin_dir)
}

/// Whether `name` is the variable `PATH`; Windows ignores the case of it.
fn is_path_var(name: &str) -> bool {
    name == "PATH" || (cfg!(windows) && name.eq_ignore_ascii_case("PATH"))
}

/// Whether two entries of `PATH` name the same directory; Windows ignores
/// the case of it, and shells there change that of the drive.
fn is_same_entry(a: &str, b: &str) -> bool {
    a == b || (cfg!(windows) && a.eq_ignore_ascii_case(b))
}

/// Puts the project's `bin` directory (see [`project_bin_dir`]) first on
/// the `PATH` in `env_vars`, so the commands Zoi runs for the project (its
/// tasks and environment steps) find the project's packages as `zoi dev`
/// and the shell hook do. A `PATH` the task's own `env` sets is kept as it
/// is.
pub fn add_project_path<S: std::hash::BuildHasher>(
    root: &Path,
    config: &config::ProjectConfig,
    env_vars: &mut HashMap<String, String, S>
) {
    if env_vars.keys().any(|name| is_path_var(name)) {
        return;
    }
    let Some(bin_dir) = project_bin_dir(root, config) else {
        return;
    };
    let mut entries = vec![bin_dir];
    if let Some(path) = std::env::var_os("PATH") {
        entries.extend(std::env::split_paths(&path));
    }
    if let Ok(path) = std::env::join_paths(entries) {
        env_vars
            .insert("PATH".to_string(), path.to_string_lossy().into_owned());
    }
}

/// Runs the project's `checks()` commands with `env_vars` set and reports
/// which fail.
fn check_packages(
    config: &config::ProjectConfig,
    env_vars: &HashMap<String, String>
) -> Result<()> {
    if config.packages.is_empty() {
        return Ok(());
    }
    println!("\nRunning checks...");
    let mut all_ok = true;
    for package in &config.packages {
        print!("- Checking for '{}': ", package.name.cyan());
        let _ = io::stdout().flush();

        let status = executor::get_shell_command(&package.check)
            .envs(env_vars)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;

        if status.success() {
            println!("{}", "OK".green());
        } else {
            println!("{}", "MISSING".red());
            all_ok = false;
        }
    }
    if !all_ok {
        return Err(anyhow!("One or more checks failed."));
    }
    Ok(())
}

/// Variable naming the project root the shell hook activated.
const HOOK_ROOT_VAR: &str = "ZOI_HOOK_ROOT";
/// Variable holding the directory the shell hook put at the front of
/// `PATH`, so it can be taken out again.
const HOOK_PATH_VAR: &str = "ZOI_HOOK_PATH";
/// Variable listing (`:`-separated) the variables the shell hook set.
const HOOK_VARS_VAR: &str = "ZOI_HOOK_VARS";
/// Prefix of the variables keeping the value a hooked variable had before
/// the hook set it.
const HOOK_OLD_PREFIX: &str = "ZOI_HOOK_OLD_";
/// Variable naming the project the shell hook said is not approved, so it
/// says so once and not at every prompt.
const HOOK_NOTICE_VAR: &str = "ZOI_HOOK_NOTICE";

/// What the shell hook applies while the shell is inside a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookTarget {
    /// The project root (the directory holding `zoi.lua`).
    pub root: PathBuf,
    /// The project's `bin` directory, put at the front of `PATH`. Set only
    /// when the project keeps its packages local and the directory exists.
    pub bin_dir: Option<PathBuf>,
    /// Variables to export: the `shell()` environment and, when an
    /// environment alias was given, that environment's variables.
    pub vars: BTreeMap<String, String>
}

/// One change the shell hook makes to the shell's environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvChange {
    /// Export the variable with this value.
    Set(String, String),
    /// Remove the variable.
    Unset(String)
}

/// Whether `name` can be used as an environment variable name in every
/// supported shell.
fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Resolves a platform-or-plain environment map for `platform`.
fn resolve_env_map(
    map: &config::PlatformOrEnvMap,
    platform: &str
) -> HashMap<String, String> {
    match map {
        config::PlatformOrEnvMap::EnvMap(m) => m.clone(),
        config::PlatformOrEnvMap::Platform(p) => p
            .get(platform)
            .or_else(|| p.get("default"))
            .cloned()
            .unwrap_or_default()
    }
}

/// Builds what the shell hook applies for the project at `root`.
///
/// # Errors
///
/// Returns an error if the platform cannot be determined or `env_alias`
/// names no environment.
pub fn hook_target(
    root: &Path,
    config: &config::ProjectConfig,
    env_alias: Option<&str>
) -> Result<HookTarget> {
    let platform = utils::get_platform()?;
    let mut vars = BTreeMap::new();
    if let Some(shell_spec) = &config.shell {
        vars.extend(resolve_env_map(&shell_spec.env, &platform));
    }
    if let Some(alias) = env_alias {
        let env_spec = config
            .environments
            .iter()
            .find(|e| e.cmd == alias)
            .ok_or_else(|| anyhow!("Environment '{alias}' not found"))?;
        vars.extend(resolve_env_map(&env_spec.env, &platform));
    }
    // `PATH` is the hook's own to manage; names a shell cannot export are
    // left out rather than breaking the generated script.
    vars.retain(|name, _| !is_path_var(name) && is_valid_var_name(name));

    Ok(HookTarget {
        root: root.to_path_buf(),
        bin_dir: project_bin_dir(root, config),
        vars
    })
}

/// Computes the changes that move the shell from its `current` environment
/// to `target` (`None`: outside any project).
///
/// Every call starts from the environment as it was before the hook touched
/// it: the directory the hook added to `PATH` is taken out (so `PATH` never
/// grows from one prompt to the next) and the variables it set get back
/// the values saved in `ZOI_HOOK_OLD_<NAME>`. Leaving a project restores
/// exactly that; outside a project with nothing to undo, there are no
/// changes.
pub fn hook_changes<S: std::hash::BuildHasher>(
    current: &HashMap<String, String, S>,
    target: Option<&HookTarget>
) -> Vec<EnvChange> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let old_key = |name: &str| format!("{HOOK_OLD_PREFIX}{name}");
    let previous_vars: Vec<&str> = current
        .get(HOOK_VARS_VAR)
        .map(|vars| {
            vars.split(':')
                .filter(|name| is_valid_var_name(name))
                .collect()
        })
        .unwrap_or_default();
    let previous_entry = current
        .get(HOOK_PATH_VAR)
        .map(String::as_str)
        .filter(|entry| !entry.is_empty());
    let path = current.get("PATH").cloned().unwrap_or_default();
    let base_entries: Vec<&str> = path
        .split(sep)
        .filter(|entry| {
            !entry.is_empty()
                && !previous_entry.is_some_and(|p| is_same_entry(entry, p))
        })
        .collect();
    // The value a variable had before the hook set it.
    let base_value = |name: &str| -> Option<String> {
        if previous_vars.contains(&name) {
            current.get(&old_key(name)).cloned()
        } else {
            current.get(name).cloned()
        }
    };

    let mut changes = Vec::new();
    let set = |changes: &mut Vec<EnvChange>, name: &str, value: &str| {
        if current.get(name).map(String::as_str) != Some(value) {
            changes.push(EnvChange::Set(name.to_string(), value.to_string()));
        }
    };
    let unset = |changes: &mut Vec<EnvChange>, name: &str| {
        if current.contains_key(name) {
            changes.push(EnvChange::Unset(name.to_string()));
        }
    };
    let restore = |changes: &mut Vec<EnvChange>, name: &str| {
        match current.get(&old_key(name)) {
            Some(value) => {
                if current.get(name) != Some(value) {
                    changes
                        .push(EnvChange::Set(name.to_string(), value.clone()));
                }
            }
            None => {
                if current.contains_key(name) {
                    changes.push(EnvChange::Unset(name.to_string()));
                }
            }
        }
        if current.contains_key(&old_key(name)) {
            changes.push(EnvChange::Unset(old_key(name)));
        }
    };

    let Some(target) = target else {
        if previous_entry.is_some() {
            set(&mut changes, "PATH", &base_entries.join(&sep.to_string()));
        }
        for name in &previous_vars {
            restore(&mut changes, name);
        }
        for bookkeeping in [HOOK_ROOT_VAR, HOOK_PATH_VAR, HOOK_VARS_VAR] {
            unset(&mut changes, bookkeeping);
        }
        return changes;
    };

    let bin = target
        .bin_dir
        .as_ref()
        .map(|dir| dir.to_string_lossy().into_owned());
    let mut entries: Vec<&str> = base_entries
        .into_iter()
        .filter(|entry| !bin.as_ref().is_some_and(|b| is_same_entry(entry, b)))
        .collect();
    if let Some(bin) = &bin {
        entries.insert(0, bin);
    }
    if bin.is_some() || previous_entry.is_some() {
        set(&mut changes, "PATH", &entries.join(&sep.to_string()));
    }

    for name in &previous_vars {
        if !target.vars.contains_key(*name) {
            restore(&mut changes, name);
        }
    }
    for (name, value) in &target.vars {
        match base_value(name) {
            Some(base) => set(&mut changes, &old_key(name), &base),
            None => unset(&mut changes, &old_key(name))
        }
        set(&mut changes, name, value);
    }

    set(&mut changes, HOOK_ROOT_VAR, &target.root.to_string_lossy());
    match &bin {
        Some(bin) => set(&mut changes, HOOK_PATH_VAR, bin),
        None => unset(&mut changes, HOOK_PATH_VAR)
    }
    if target.vars.is_empty() {
        unset(&mut changes, HOOK_VARS_VAR);
    } else {
        let names: Vec<&str> = target.vars.keys().map(String::as_str).collect();
        set(&mut changes, HOOK_VARS_VAR, &names.join(":"));
    }
    changes
}

/// Quotes `value` as a single POSIX shell word.
fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Quotes `value` as a single fish word.
fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Quotes `value` as an Elvish single-quoted string.
fn elvish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The entries of the `PATH` `value` of Windows as the shells ported to it
/// from Unix (those of Git and MSYS2) write them, `/c/dir` for `C:\dir`. They
/// give the programs they start, like Zoi, the form of Windows again.
pub fn msys_path_entries(value: &str) -> Vec<String> {
    value
        .split(';')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let entry = entry.strip_prefix(r"\\?\").unwrap_or(entry);
            let entry = entry.replace('\\', "/");
            match entry.split_once(':') {
                Some((drive, rest)) if drive.len() == 1 => {
                    format!("/{}{rest}", drive.to_ascii_lowercase())
                }
                _ => entry
            }
        })
        .collect()
}

/// Renders environment changes as a script for `shell` to evaluate.
pub fn render_changes(shell: Shell, changes: &[EnvChange]) -> String {
    // What `PATH` is to a shell that came from Unix.
    let path_entries = |value: &str| -> Vec<String> {
        if cfg!(windows) {
            return msys_path_entries(value);
        }
        value.split(':').map(ToString::to_string).collect()
    };
    let mut script = String::new();
    for change in changes {
        let line = match (shell, change) {
            (Shell::Bash | Shell::Zsh, EnvChange::Set(k, v)) if k == "PATH" => {
                format!(
                    "export {k}={}",
                    posix_quote(&path_entries(v).join(":"))
                )
            }
            (Shell::Bash | Shell::Zsh, EnvChange::Set(k, v)) => {
                format!("export {k}={}", posix_quote(v))
            }
            (Shell::Bash | Shell::Zsh, EnvChange::Unset(k)) => {
                format!("unset {k}")
            }
            (Shell::Fish, EnvChange::Set(k, v)) if k == "PATH" => {
                let entries: Vec<String> = path_entries(v)
                    .iter()
                    .filter(|entry| !entry.is_empty())
                    .map(|entry| fish_quote(entry))
                    .collect();
                format!("set -gx PATH {}", entries.join(" "))
            }
            (Shell::Fish, EnvChange::Set(k, v)) => {
                format!("set -gx {k} {}", fish_quote(v))
            }
            (Shell::Fish, EnvChange::Unset(k)) => format!("set -e {k}"),
            (Shell::PowerShell, EnvChange::Set(k, v)) => {
                format!("$env:{k} = {}", utils::powershell_quote(v))
            }
            (Shell::PowerShell, EnvChange::Unset(k)) => {
                format!("Remove-Item -ErrorAction SilentlyContinue Env:{k}")
            }
            (Shell::Elvish, EnvChange::Set(k, v)) => {
                format!("set E:{k} = {}", elvish_quote(v))
            }
            (Shell::Elvish, EnvChange::Unset(k)) => format!("unset-env {k}"),
            _ => continue
        };
        script.push_str(&line);
        script.push('\n');
    }
    script
}

/// Builds the script the shell hook evaluates at each prompt: the changes
/// for the project containing the current directory (searched upward), or
/// those undoing a project the shell has left.
///
/// Outside a project, with nothing to undo, the script is empty. A project
/// that is not approved (see [`crate::trust`]) counts as none: its `zoi.lua`
/// is not evaluated, and one line on stderr says so when the shell enters
/// it.
///
/// # Errors
///
/// Returns an error if the project's `zoi.lua` cannot be evaluated or
/// `env_alias` names no environment.
pub fn export_shell(env_alias: Option<&str>, shell: Shell) -> Result<String> {
    let current = config::process_env();
    let mut unapproved = None;
    let approved_target = |root: &Path| -> Result<Option<HookTarget>> {
        if !crate::trust::is_approved(root)? {
            return Ok(None);
        }
        let config = config::load_from(root)?;
        hook_target(root, &config, env_alias).map(Some)
    };
    let root = zoi_core::utils::current_dir_if_any()?
        .and_then(|dir| config::find_project_root(&dir));
    let target = match root {
        Some(root) => match approved_target(&root) {
            Ok(None) => {
                unapproved = Some(root);
                None
            }
            Ok(target) => target,
            // The project the shell came from is left all the same. While
            // one's own `zoi.lua` is being edited, its settings stay.
            Err(e)
                if env_alias.is_none()
                    && current
                        .get(HOOK_ROOT_VAR)
                        .is_some_and(|old| Path::new(old) != root) =>
            {
                eprintln!("zoi: {e:#}");
                None
            }
            Err(e) => return Err(e)
        },
        None if env_alias.is_some() => {
            return Err(anyhow!(
                "No 'zoi.lua' found in this directory or above."
            ));
        }
        None => None
    };
    let mut changes = hook_changes(&current, target.as_ref());
    let noticed = current.get(HOOK_NOTICE_VAR);
    if let Some(root) = unapproved {
        // The path as printed: control characters in a directory's name are
        // shown escaped.
        let root = root.to_string_lossy();
        if noticed.map(String::as_str) != Some(&*root) {
            eprintln!(
                "zoi: the project in {} is not approved; run 'zoi env allow' \
                 to let the shell hook use it",
                root.escape_debug()
            );
            changes.push(EnvChange::Set(
                HOOK_NOTICE_VAR.to_string(),
                root.into_owned()
            ));
        }
    } else if noticed.is_some() {
        changes.push(EnvChange::Unset(HOOK_NOTICE_VAR.to_string()));
    }
    Ok(render_changes(shell, &changes))
}

/// The forms `PATH` has on Windows.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_shells_on_windows_get_their_own_paths() {
        assert_eq!(
            msys_path_entries(r"C:\my dir\bin;;\\?\D:\x;/usr/bin"),
            ["/c/my dir/bin", "/d/x", "/usr/bin"]
        );
    }
}
