use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use colored::Colorize;
use dialoguer::Select;
use dialoguer::theme::ColorfulTheme;
use rayon::prelude::*;
use zoi_core::utils;

use super::{config, executor};

/// Executes one or more project tasks concurrently with dependency resolution.
///
/// This runner performs:
/// - Dependency Resolution: Builds a DAG of tasks using topological sort.
/// - Stage Grouping: Identifies independent tasks that can run in parallel.
/// - Parallel Execution: Uses `rayon` to execute stages concurrently.
/// - Incremental Builds: Uses file-based hashing (`cache_files`) to skip tasks
///   if their inputs haven't changed and their `outputs` are there.
///
/// # Errors
///
/// Returns an error if no commands are defined, task dependencies cannot be
/// resolved, a task has `outputs` without `cache_files`, or if any task
/// execution fails.
pub fn run(
    cmd_alias: Option<&str>,
    args: &[String],
    config: &config::ProjectConfig
) -> Result<()> {
    if config.commands.is_empty() {
        return Err(anyhow!("No commands defined in zoi.lua"));
    }

    let target_alias = if let Some(alias) = cmd_alias {
        alias.to_string()
    } else {
        if !args.is_empty() {
            return Err(anyhow!(
                "Cannot pass arguments when in interactive mode."
            ));
        }
        if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
            let names: Vec<&str> =
                config.commands.iter().map(|c| c.cmd.as_str()).collect();
            return Err(anyhow!(
                "No task given, and there is no terminal to choose one on. \
                 Run 'zoi run <task>'; zoi.lua defines: {}",
                names.join(", ")
            ));
        }
        let selections: Vec<&str> =
            config.commands.iter().map(|c| c.cmd.as_str()).collect();
        let selection = Select::with_theme(&ColorfulTheme::default())
            .with_prompt("Choose a command to run")
            .items(&selections)
            .default(0)
            .interact_opt()?
            .ok_or(anyhow!("No command chosen."))?;

        config
            .commands
            .get(selection)
            .ok_or_else(|| anyhow!("Invalid selection"))?
            .cmd
            .clone()
    };

    let platform = utils::get_platform()?;
    let mut resolved_tasks = Vec::new();
    let mut visited = HashSet::new();
    let mut stack = HashSet::new();

    resolve_task_dependencies(
        &target_alias,
        config,
        &mut resolved_tasks,
        &mut visited,
        &mut stack
    )?;

    if let Some(task) = config.commands.iter().find(|task| {
        !task.outputs.is_empty()
            && task.cache_files.is_none()
            && resolved_tasks.contains(&task.cmd)
    }) {
        return Err(anyhow!(
            "Task '{}' has 'outputs' but no 'cache_files'. Without them it \
             always runs, so its outputs are never looked at.",
            task.cmd
        ));
    }

    let stages = group_tasks_into_stages(&resolved_tasks, config)?;
    let root = zoi_core::utils::current_dir()?;

    for stage in stages {
        stage.into_par_iter().try_for_each(|task_alias| {
            let cmd_spec = config
                .commands
                .iter()
                .find(|c| c.cmd == task_alias)
                .ok_or_else(|| anyhow!("Task '{task_alias}' not found"))?;
            let task_args = if task_alias == target_alias {
                args
            } else {
                &[]
            };
            let (command_line, mut env_vars) =
                resolve_task(cmd_spec, task_args, &platform)?;

            let current_hash = match &cmd_spec.cache_files {
                Some(files) => {
                    task_cache_key(&root, files, &command_line, &env_vars)?
                }
                None => None
            };

            if let Some(hash) = &current_hash
                && is_task_cached(&task_alias, hash)?
                && missing_output(&root, &cmd_spec.outputs)?.is_none()
            {
                println!(
                    "{} Task '{}' is up to date. Skipping.",
                    "::".bold().green(),
                    task_alias
                );
                return Ok(());
            }

            super::environment::add_project_path(&root, config, &mut env_vars);
            println!(
                "{} Running command: {}...",
                "::".bold().blue(),
                cmd_spec.cmd.bold()
            );
            executor::run_named_shell_command(
                &format!("Task '{task_alias}'"),
                &command_line,
                &env_vars
            )?;

            if let Some(hash) = &current_hash {
                update_task_cache(&task_alias, hash)?;
                if let Some(output) = missing_output(&root, &cmd_spec.outputs)?
                {
                    eprintln!(
                        "{}: Task '{task_alias}' made no file that its output \
                         '{output}' matches, so it will run every time.",
                        "Warning".yellow().bold()
                    );
                }
            }

            Ok::<(), anyhow::Error>(())
        })?;
    }

    Ok(())
}

/// Recursively resolves task dependencies and produces a topologically sorted
/// list.
fn resolve_task_dependencies(
    alias: &str,
    config: &config::ProjectConfig,
    resolved: &mut Vec<String>,
    visited: &mut HashSet<String>,
    stack: &mut HashSet<String>
) -> Result<()> {
    if stack.contains(alias) {
        return Err(anyhow!("Circular dependency detected in tasks: {alias}"));
    }
    if visited.contains(alias) {
        return Ok(());
    }

    stack.insert(alias.to_string());

    let cmd_spec =
        config
            .commands
            .iter()
            .find(|c| c.cmd == alias)
            .ok_or_else(|| {
                anyhow!("Command alias '{alias}' not found in zoi.lua")
            })?;

    if let Some(deps) = &cmd_spec.depends_on {
        for dep in deps {
            resolve_task_dependencies(dep, config, resolved, visited, stack)?;
        }
    }

    stack.remove(alias);
    visited.insert(alias.to_string());
    resolved.push(alias.to_string());
    Ok(())
}

/// Groups tasks into execution stages where tasks in each stage can run in
/// parallel.
fn group_tasks_into_stages(
    resolved_tasks: &[String],
    config: &config::ProjectConfig
) -> Result<Vec<Vec<String>>> {
    let mut in_degree = HashMap::new();
    let mut adj = HashMap::new();

    for alias in resolved_tasks {
        in_degree.insert(alias.clone(), 0);
    }

    for alias in resolved_tasks {
        let cmd_spec = config
            .commands
            .iter()
            .find(|c| c.cmd == *alias)
            .ok_or_else(|| {
                anyhow!(
                    "Command spec for '{alias}' disappeared during task \
                     grouping"
                )
            })?;
        if let Some(deps) = &cmd_spec.depends_on {
            for dep in deps {
                if resolved_tasks.contains(dep) {
                    adj.entry(dep.clone())
                        .or_insert_with(Vec::new)
                        .push(alias.clone());
                    let degree = in_degree.get_mut(alias).ok_or_else(|| {
                        anyhow!("Task '{alias}' missing from in_degree map")
                    })?;
                    *degree += 1;
                }
            }
        }
    }

    let mut stages = Vec::new();
    let mut current_stage: Vec<String> = in_degree
        .iter()
        .filter(|&(_, &d)| d == 0)
        .map(|(a, _)| a.clone())
        .collect();

    while !current_stage.is_empty() {
        let mut next_stage = Vec::new();
        for task in &current_stage {
            if let Some(neighbors) = adj.get(task) {
                for neighbor in neighbors {
                    let degree =
                        in_degree.get_mut(neighbor).ok_or_else(|| {
                            anyhow!(
                                "Neighbor task '{neighbor}' missing from \
                                 in_degree map"
                            )
                        })?;
                    *degree -= 1;
                    if *degree == 0 {
                        next_stage.push(neighbor.clone());
                    }
                }
            }
        }
        stages.push(current_stage);
        current_stage = next_stage;
    }

    Ok(stages)
}

/// The command line a task runs on `platform`, with `args` appended (see
/// [`append_args`]), and the environment variables it sets.
///
/// # Errors
///
/// Returns an error if the task has no command for `platform`.
fn resolve_task(
    command_to_run: &config::CommandSpec,
    args: &[String],
    platform: &str
) -> Result<(String, HashMap<String, String>)> {
    let run_cmd = match &command_to_run.run {
        config::PlatformOrString::String(s) => s.clone(),
        config::PlatformOrString::Platform(p) => p
            .get(platform)
            .or_else(|| p.get("default"))
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "No command found for platform '{platform}' and no \
                     default specified"
                )
            })?
    };

    let env_vars = match &command_to_run.env {
        config::PlatformOrEnvMap::EnvMap(m) => m.clone(),
        config::PlatformOrEnvMap::Platform(p) => p
            .get(platform)
            .or_else(|| p.get("default"))
            .cloned()
            .unwrap_or_default()
    };

    Ok((append_args(&run_cmd, args), env_vars))
}

/// Appends `args` to a task's command line, each quoted as one word for
/// the shell that runs it (`bash`, or `pwsh` on Windows), so an argument is
/// passed to the command as written and never run as shell code.
pub fn append_args(command: &str, args: &[String]) -> String {
    let mut full_command = command.to_string();
    for arg in args {
        full_command.push(' ');
        if cfg!(target_os = "windows") {
            full_command.push_str(&zoi_core::utils::powershell_quote(arg));
        } else {
            full_command.push('\'');
            full_command.push_str(&arg.replace('\'', "'\\''"));
            full_command.push('\'');
        }
    }
    full_command
}

/// Returns the path to the task cache file.
fn get_task_cache_path() -> Result<PathBuf> {
    let current_dir = zoi_core::utils::current_dir()?;
    let cache_dir = current_dir.join(".zoi").join("cache");
    fs::create_dir_all(&cache_dir)?;
    Ok(cache_dir.join("tasks.json"))
}

/// Reads the task cache from disk.
fn read_task_cache() -> Result<HashMap<String, String>> {
    let path = get_task_cache_path()?;
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let content = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&content).unwrap_or_default())
}

/// Checks if a task is already cached with the given hash.
fn is_task_cached(alias: &str, current_hash: &str) -> Result<bool> {
    let cache = read_task_cache()?;
    Ok(cache.get(alias).is_some_and(|h| h == current_hash))
}

/// Serialises the read-modify-write of the task cache: the tasks of a stage
/// run in parallel and each records its hash when it finishes.
static TASK_CACHE_LOCK: Mutex<()> = Mutex::new(());

/// Updates the task cache with a new hash for the specified task.
fn update_task_cache(alias: &str, hash: &str) -> Result<()> {
    let _guard = TASK_CACHE_LOCK
        .lock()
        .map_err(|e| anyhow!("Task cache lock poisoned: {e}"))?;
    let mut cache = read_task_cache()?;
    cache.insert(alias.to_string(), hash.to_string());
    let path = get_task_cache_path()?;
    let content = serde_json::to_string_pretty(&cache)?;
    fs::write(path, content)?;
    Ok(())
}

/// Adds every file under `dir` (recursively, symlinks not followed) to
/// `files`.
fn collect_files_under(
    dir: &Path,
    files: &mut BTreeSet<PathBuf>
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files_under(&path, files)?;
        } else if path.is_file() {
            files.insert(path);
        }
    }
    Ok(())
}

/// The files `patterns` name, relative to `root`, sorted.
///
/// Each pattern is a glob (`*`, `?`, `[...]`, and `**` for any number of
/// directories); a directory it matches stands for every file under it, so
/// `src/**` and `src` both cover all of `src`.
///
/// # Errors
///
/// Returns an error if a pattern is invalid or a matched path cannot be
/// read.
pub fn cache_input_files(
    root: &Path,
    patterns: &[String]
) -> Result<Vec<PathBuf>> {
    let mut files = BTreeSet::new();
    for pattern in patterns {
        let full = if Path::new(pattern).is_absolute() {
            pattern.clone()
        } else {
            format!(
                "{}/{pattern}",
                glob::Pattern::escape(&root.to_string_lossy())
            )
        };
        // `glob` matches a trailing `**` against the directories below only
        // (not the files, nor the directory itself): `**/*` adds the files.
        let mut globs = vec![full.clone()];
        if full.ends_with("**") {
            globs.push(format!("{full}/*"));
        }
        let entries = globs
            .iter()
            .map(|g| glob::glob(g))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                anyhow!("Invalid file pattern '{pattern}' in a task: {e}")
            })?;
        for entry in entries.into_iter().flatten() {
            let path = entry?;
            if path.is_dir() {
                collect_files_under(&path, &mut files)?;
            } else if path.is_file() {
                files.insert(path);
            }
        }
    }
    Ok(files
        .into_iter()
        .map(|path| {
            path.strip_prefix(root)
                .map(Path::to_path_buf)
                .unwrap_or(path)
        })
        .collect())
}

/// The first of a task's `outputs` patterns that matches no file under `root`.
///
/// # Errors
///
/// Returns an error if a pattern is invalid or a matched path cannot be
/// read.
fn missing_output<'a>(
    root: &Path,
    outputs: &'a [String]
) -> Result<Option<&'a String>> {
    for output in outputs {
        if cache_input_files(root, std::slice::from_ref(output))?.is_empty() {
            return Ok(Some(output));
        }
    }
    Ok(None)
}

/// The cache key of a task: a SHA-512 over its command line (arguments
/// included), its environment, and the paths and contents of the files its
/// `cache_files` patterns match.
///
/// `None` when the patterns match no file: there is nothing to tell an
/// up-to-date run by, so the task always runs.
///
/// # Errors
///
/// Returns an error if a pattern is invalid or a file cannot be read.
fn task_cache_key(
    root: &Path,
    patterns: &[String],
    command_line: &str,
    env_vars: &HashMap<String, String>
) -> Result<Option<String>> {
    use sha2::Digest;
    let files = cache_input_files(root, patterns)?;
    if files.is_empty() {
        return Ok(None);
    }
    let mut hasher = sha2::Sha512::new();
    // Every field is length-prefixed, so no two different inputs hash the
    // same bytes.
    let mut field = |bytes: &[u8]| {
        hasher.update(
            u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes()
        );
        hasher.update(bytes);
    };
    field(b"zoi-task-cache-v2");
    field(command_line.as_bytes());
    let env: BTreeMap<&String, &String> = env_vars.iter().collect();
    for (name, value) in env {
        field(name.as_bytes());
        field(value.as_bytes());
    }
    for file in &files {
        field(file.to_string_lossy().as_bytes());
        field(&fs::read(root.join(file))?);
    }
    Ok(Some(hex::encode(hasher.finalize())))
}
