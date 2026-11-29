use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use colored::Colorize;
use glob::Pattern;
use serde::{Deserialize, Serialize};
use zoi_core::{sysroot, types, utils};

include!(concat!(env!("OUT_DIR"), "/generated_builtin_hooks.rs"));

/// Manages system-wide "Global Transaction Hooks".
///
/// Unlike package-specific hooks, global hooks are triggered based on the
/// file paths modified during a transaction. For example, if any package
/// touches a file in `/usr/share/fonts`, a global hook can automatically
/// run `fc-cache` exactly once at the end of the transaction.
///
/// Hooks are verified against a local trust database (`trusted_hashes.json`)
/// before execution to prevent unauthorized arbitrary command execution.

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GlobalHook {
    /// The unique name of the hook.
    pub name: String,
    /// A human-readable description of what the hook does.
    pub description: String,
    /// Optional list of compatible platforms (e.g. `["linux", "macos"]`).
    pub platforms: Option<Vec<String>>,
    /// The conditions that trigger this hook.
    pub trigger: HookTrigger,
    /// The action to perform when the hook is triggered.
    pub action: HookAction,
    /// Whether this is a builtin hook provided by Zoi.
    #[serde(skip)]
    pub is_builtin: bool,
    /// Whether the hook is bundled by an installed package whose archive
    /// signature verified against its registry's trusted keys. Such a hook
    /// is as trusted as the package itself, which already runs its own
    /// install hooks, so it runs without a trust prompt.
    #[serde(skip)]
    pub from_verified_package: bool
}

/// Defines when a global hook should be triggered.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct HookTrigger {
    /// Glob patterns for file paths that trigger the hook.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Directories that trigger the hook if any file within them is modified.
    #[serde(default)]
    pub dirs: Vec<String>,
    /// The operation types (e.g. "install", "upgrade", "remove") that trigger
    /// the hook.
    #[serde(default)]
    pub operation: Vec<String>,
    /// Specific package names that trigger the hook when modified.
    #[serde(default)]
    pub packages: Vec<String>
}

/// Defines the action to take when a global hook is triggered.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct HookAction {
    /// When the hook should run relative to the transaction.
    pub when: HookWhen,
    /// The shell command to execute.
    pub exec: String
}

/// When a global hook should run.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum HookWhen {
    /// Runs before any package operations in the transaction.
    #[serde(rename = "PreTransaction")]
    PreTransaction,
    /// Runs after all package operations in the transaction have completed.
    #[serde(rename = "PostTransaction")]
    PostTransaction
}

/// Gets the directory where user-specific hooks are stored.
///
/// # Errors
///
/// Returns an error if the user home directory cannot be found or if creating
/// the hooks directory fails.
pub fn get_user_hooks_dir() -> Result<PathBuf> {
    let dir = utils::get_user_data_dir()?.join("hooks");
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
    }
    Ok(dir)
}

/// Gets the directory where system-wide hooks are stored.
///
/// # Errors
///
/// This function is currently infallible but returns a `Result` for
/// consistency.
pub fn get_system_hooks_dir() -> Result<PathBuf> {
    Ok(utils::get_system_config_dir().join("hooks"))
}

/// Loads all available global hooks from builtin, system, user, and package
/// store locations.
///
/// When the process runs with an effective UID of 0 (e.g. under `sudo`), only
/// root-controlled locations are considered: see [`load_hooks_for_privilege`].
///
/// # Errors
///
/// Returns an error if loading hooks from system, user, or package store
/// directories fails.
pub fn load_all_hooks() -> Result<Vec<GlobalHook>> {
    load_hooks_for_privilege(utils::is_effective_root())
}

/// Whether the package installed in `version_dir` was installed from an
/// archive whose signature verified (`signature_verified` in its
/// `manifest.json`).
///
/// A split package records each installed sub-package in its own
/// `manifest-<sub>.json`, and they share the version directory's `hooks/`:
/// every manifest there must be verified, so a sub-package installed from an
/// unsigned archive cannot have its hooks trusted through a signed one.
///
/// For root, each manifest must also be root-owned and not writable by other
/// users, the same rule the hook files themselves follow, so an
/// unprivileged user cannot mark a package as verified.
pub fn package_signature_verified(version_dir: &Path, as_root: bool) -> bool {
    let Ok(entries) = fs::read_dir(version_dir) else {
        return false;
    };
    let manifests: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| {
                    name == "manifest.json"
                        || (name.starts_with("manifest-")
                            && Path::new(name).extension().is_some_and(|ext| {
                                ext.eq_ignore_ascii_case("json")
                            }))
                })
        })
        .collect();
    !manifests.is_empty()
        && manifests.iter().all(|manifest| {
            (!as_root || utils::is_root_owned_and_protected(manifest))
                && fs::read_to_string(manifest)
                    .ok()
                    .and_then(|content| {
                        serde_json::from_str::<serde_json::Value>(&content).ok()
                    })
                    .and_then(|value| {
                        value.get("signature_verified")?.as_bool()
                    })
                    .unwrap_or(false)
        })
}

/// Loads global hooks, restricting the search to root-controlled locations when
/// `as_root` is `true`.
///
/// - `as_root == false`: builtin hooks, the system hooks directory, the user
///   hooks directory and hooks bundled with packages in the System, User and
///   Project stores (the historical behavior).
/// - `as_root == true`: builtin hooks, the system hooks directory and hooks
///   bundled with packages in the System store only. User and project locations
///   are writable by unprivileged users and are never loaded. Every hook file
///   (and the directory containing it) must additionally be owned by root and
///   must not be group- or world-writable; other files are skipped with a
///   warning.
///
/// # Errors
///
/// Returns an error if a hooks directory cannot be determined or created.
pub fn load_hooks_for_privilege(as_root: bool) -> Result<Vec<GlobalHook>> {
    let mut hook_map = HashMap::new();

    for (name, content) in BUILTIN_HOOKS {
        if let Ok(mut hook) = serde_yaml::from_str::<GlobalHook>(content) {
            hook.is_builtin = true;
            hook_map.insert(hook.name.clone(), hook);
        } else {
            eprintln!(
                "{}: Failed to parse builtin hook '{}'.",
                "Warning".yellow().bold(),
                name
            );
        }
    }

    // Each directory with whether its hooks come from a signature-verified
    // package.
    let mut dirs = vec![(get_system_hooks_dir()?, false)];
    if !as_root {
        dirs.push((get_user_hooks_dir()?, false));
    }

    let store_scopes: &[types::Scope] = if as_root {
        &[types::Scope::System]
    } else {
        &[
            types::Scope::System,
            types::Scope::User,
            types::Scope::Project
        ]
    };

    // Scan the package store for bundled hooks
    for &scope in store_scopes {
        if let Ok(store_root) = utils::get_store_base_dir(scope) {
            if !store_root.exists() {
                continue;
            }
            // Each package has a directory: {hash}-{name}/{version}/hooks/
            if let Ok(pkg_dirs) = fs::read_dir(store_root) {
                for pkg_dir_entry in pkg_dirs.flatten() {
                    let pkg_dir = pkg_dir_entry.path();
                    if !pkg_dir.is_dir() {
                        continue;
                    }
                    // Iterate over version directories
                    if let Ok(version_dirs) = fs::read_dir(&pkg_dir) {
                        for version_dir_entry in version_dirs.flatten() {
                            let version_dir = version_dir_entry.path();
                            if !version_dir.is_dir()
                                || version_dir
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    == Some("latest")
                                || version_dir
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    == Some("dependents")
                            {
                                continue;
                            }
                            let hooks_dir = version_dir.join("hooks");
                            if hooks_dir.exists() && hooks_dir.is_dir() {
                                let verified = package_signature_verified(
                                    &version_dir,
                                    as_root
                                );
                                dirs.push((hooks_dir, verified));
                            }
                        }
                    }
                }
            }
        }
    }

    for (dir, verified) in dirs {
        if !dir.exists() {
            continue;
        }
        if as_root && !utils::is_root_owned_and_protected(&dir) {
            eprintln!(
                "{}: Ignoring hooks directory {} because it is not owned by \
                 root or is writable by other users.",
                "Warning".yellow().bold(),
                dir.display()
            );
            continue;
        }
        let mut hook_paths = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                hook_paths.push(entry.path());
            }
        }
        hook_paths.sort();
        for path in hook_paths {
            if path.is_file() {
                let is_hook = path.to_string_lossy().ends_with(".hook.yaml")
                    || path.extension().and_then(|s| s.to_str())
                        == Some("yaml");

                if is_hook
                    && as_root
                    && !utils::is_root_owned_and_protected(&path)
                {
                    eprintln!(
                        "{}: Ignoring hook {} because it is not owned by root \
                         or is writable by other users.",
                        "Warning".yellow().bold(),
                        path.display()
                    );
                    continue;
                }

                if is_hook
                    && let Ok(content) = fs::read_to_string(&path)
                    && let Ok(mut hook) =
                        serde_yaml::from_str::<GlobalHook>(&content)
                {
                    hook.from_verified_package = verified;
                    hook_map.insert(hook.name.clone(), hook);
                }
            }
        }
    }

    let mut hooks: Vec<GlobalHook> = hook_map.into_values().collect();
    hooks.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(hooks)
}

/// Normalizes a file path to be relative to the sysroot and uses forward
/// slashes.
///
/// Placeholder stripping uses the canonical
/// [`zoi_core::utils::strip_staging_placeholder`] helper so hook matching
/// agrees with `expand_placeholders` in `zoi-core`, `expand_pooled_path` in
/// `zoi-install`, and the staging mapping in `zoi-package`.
fn normalized_relative_path(file: &str, sysroot: Option<&Path>) -> String {
    let without_placeholder = utils::strip_staging_placeholder(file);
    let mut owned = PathBuf::from(&without_placeholder);
    // Map old expanded-absolute home records back to home-relative form so
    // placeholder triggers keep matching them (e.g.
    // `/home/user/.local/...` -> `.local/...`).
    if owned.is_absolute()
        && let Some(home) = utils::get_user_home()
        && let Ok(stripped) = owned.strip_prefix(&home)
    {
        owned = stripped.to_path_buf();
    }
    let file_path = owned;
    let relative_file = if let Some(root) = sysroot {
        file_path.strip_prefix(root).unwrap_or(&file_path)
    } else if file_path.is_absolute() {
        let mut components = file_path.components();
        components.next();
        components.as_path()
    } else {
        &file_path
    };

    relative_file
        .to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

/// Normalizes a hook trigger path.
fn normalized_hook_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

/// Checks if a modified file matches a trigger directory.
fn matches_trigger_dir(dir: &str, modified_file: &str) -> bool {
    let dir = normalized_hook_path(&utils::strip_staging_placeholder(dir));
    !dir.is_empty()
        && (modified_file == dir
            || modified_file
                .strip_prefix(&dir)
                .is_some_and(|suffix| suffix.starts_with('/')))
}

/// Checks if a hook trigger matches any of the modified files or packages.
pub fn trigger_matches_modified_files(
    trigger: &HookTrigger,
    modified_files: &[String],
    modified_packages: &[String]
) -> bool {
    let sysroot = sysroot::get_sysroot();

    // Check package name triggers first (fastest)
    for pkg in modified_packages {
        for pkg_pattern in &trigger.packages {
            if pkg == pkg_pattern {
                return true;
            }
        }
        // Backward compatibility: some hooks might use 'paths' for package
        // names
        for path_pattern in &trigger.paths {
            if pkg == path_pattern {
                return true;
            }
        }
    }

    for file in modified_files {
        let relative_file = normalized_relative_path(file, sysroot.as_deref());

        for dir in &trigger.dirs {
            if matches_trigger_dir(dir, &relative_file) {
                return true;
            }
        }

        for path_pattern in &trigger.paths {
            // Support treating paths ending in / as directory triggers (Arch
            // style)
            if path_pattern.ends_with('/') {
                let dir_pattern = path_pattern.trim_end_matches('/');
                if matches_trigger_dir(dir_pattern, &relative_file) {
                    return true;
                }
            }

            // Hook authors may write absolute globs (e.g.
            // `/usr/share/fonts/**`) while modified files normalize to
            // sysroot-relative form (e.g. `usr/share/fonts/...`). Normalize
            // the pattern the same way so both styles match. Triggers use
            // the same `${usrroot}`/`${usrhome}` placeholders as `zcp`
            // destinations; installed files are recorded with those
            // placeholders, while older manifests may hold expanded
            // absolute paths - so try stripped, normalized, and
            // location-expanded forms.
            let normalized_pattern = normalized_hook_path(path_pattern);
            let placeholder_stripped =
                utils::strip_staging_placeholder(path_pattern);
            let placeholder_normalized =
                normalized_hook_path(&placeholder_stripped);
            // Expanded against the canonical locations (sysroot, home) so
            // placeholder triggers also match old expanded-absolute
            // manifests and vice versa.
            let location_expanded =
                utils::expand_staging_root_placeholders(path_pattern);
            let location_expanded_normalized =
                normalized_hook_path(&location_expanded);

            let mut candidates = vec![path_pattern.as_str()];
            for extra in [
                &normalized_pattern,
                &placeholder_normalized,
                &location_expanded,
                &location_expanded_normalized
            ] {
                if !candidates.contains(&extra.as_str()) {
                    candidates.push(extra);
                }
            }

            for candidate in candidates {
                let Ok(pattern) = Pattern::new(candidate) else {
                    continue;
                };

                if pattern.matches_path(Path::new(&relative_file))
                    || pattern.matches(&relative_file)
                    || pattern.matches(file)
                {
                    return true;
                }
            }
        }
    }

    false
}

/// The files and package names a transaction is about to remove or replace,
/// taken from the installed manifests of those packages.
///
/// `PreTransaction` hooks match against these: they run while the files (and
/// hooks the packages bundle) are still on disk.
#[must_use]
pub fn pre_transaction_targets(
    manifests: &[&types::InstallManifest]
) -> (Vec<String>, Vec<String>) {
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut packages = Vec::new();
    for manifest in manifests {
        for file in &manifest.installed_files {
            if seen.insert(file.as_str()) {
                files.push(file.clone());
            }
        }
        if !packages.contains(&manifest.name) {
            packages.push(manifest.name.clone());
        }
    }
    (files, packages)
}

/// Runs `PreTransaction` hooks for packages that are about to be removed or
/// upgraded, before any of their files change.
///
/// # Errors
///
/// Returns an error if loading hooks, getting the current platform, or
/// executing a hook command fails.
pub fn run_pre_transaction_hooks(
    manifests: &[&types::InstallManifest],
    operation: &str,
    scope: types::Scope
) -> Result<()> {
    let (files, packages) = pre_transaction_targets(manifests);
    run_global_hooks(
        HookWhen::PreTransaction,
        &files,
        &packages,
        operation,
        scope
    )
}

/// Returns the location of the hook trust database.
///
/// Unprivileged runs use the user hooks directory. Runs with an effective UID
/// of 0 use `<system data dir>/hooks/trusted_hashes.json` (e.g.
/// `/var/lib/zoi/hooks/trusted_hashes.json`), so an unprivileged user cannot
/// pre-approve hooks that root will execute.
///
/// # Errors
///
/// Returns an error if the user hooks directory cannot be determined.
pub fn get_trusted_hashes_path(as_root: bool) -> Result<PathBuf> {
    if as_root {
        Ok(utils::get_system_data_dir()
            .join("hooks")
            .join("trusted_hashes.json"))
    } else {
        Ok(get_user_hooks_dir()?.join("trusted_hashes.json"))
    }
}

/// Writes the trust database, creating its directory and restricting its
/// permissions when running as root.
fn write_trusted_hashes(
    path: &Path,
    trusted: &HashMap<String, String>,
    as_root: bool
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let content = serde_json::to_string_pretty(trusted)?;
    fs::write(path, content)?;
    #[cfg(unix)]
    {
        if as_root {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = as_root;
    }
    Ok(())
}

/// Checks if a hook is trusted by comparing its hash against the trusted
/// database.
fn is_hook_trusted(hook: &GlobalHook, as_root: bool) -> Result<bool> {
    let hash = zoi_core::hash::calculate_string_hash(
        &hook.action.exec,
        zoi_core::hash::DEFAULT_ALGORITHM
    );

    let trusted_path = get_trusted_hashes_path(as_root)?;
    if as_root
        && trusted_path.exists()
        && !utils::is_root_owned_and_protected(&trusted_path)
    {
        eprintln!(
            "{}: Refusing to use hook trust database {} because it is not \
             owned by root or is writable by other users. Hook '{}' will not \
             run.",
            "SECURITY WARNING".yellow().bold(),
            trusted_path.display(),
            hook.name
        );
        return Ok(false);
    }
    let mut trusted: HashMap<String, String> = if trusted_path.exists() {
        let content = fs::read_to_string(&trusted_path)?;
        serde_json::from_str(&content).unwrap_or_default()
    } else {
        HashMap::new()
    };

    if let Some(known_hash) = trusted.get(&hook.name)
        && zoi_core::hash::bytes_match_hex(
            hook.action.exec.as_bytes(),
            known_hash
        )
    {
        // Trust recorded as SHA-256 by an earlier version: record the
        // SHA-512 from now on. Failing to rewrite the file changes nothing.
        if known_hash != &hash {
            trusted.insert(hook.name.clone(), hash);
            let _ = write_trusted_hashes(&trusted_path, &trusted, as_root);
        }
        return Ok(true);
    }

    println!(
        "\n{}: Untrusted global hook detected: {}",
        "SECURITY WARNING".yellow().bold(),
        hook.name.cyan()
    );
    println!("Description: {}", hook.description);
    println!("Execution: {}", hook.action.exec.dimmed());
    println!(
        "Hooks can execute arbitrary commands with your user's permissions."
    );

    if utils::ask_for_confirmation(
        "Do you trust this hook and want to execute it?",
        false
    ) {
        trusted.insert(hook.name.clone(), hash);
        write_trusted_hashes(&trusted_path, &trusted, as_root)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Runs all global hooks that match the given criteria.
///
/// # Arguments
///
/// * `when` - Whether to run pre-transaction or post-transaction hooks.
/// * `modified_files` - List of files modified during the transaction.
/// * `modified_packages` - List of packages modified during the transaction.
/// * `operation` - The type of operation being performed (e.g. "install").
/// * `scope` - The installation scope.
///
/// # Errors
///
/// Returns an error if loading hooks, getting the current platform, or
/// executing a hook command fails.
pub fn run_global_hooks(
    when: HookWhen,
    modified_files: &[String],
    modified_packages: &[String],
    operation: &str,
    scope: types::Scope
) -> Result<()> {
    let as_root = utils::is_effective_root();
    let all_hooks = load_hooks_for_privilege(as_root)?;
    let mut triggered_hooks = HashSet::new();
    let current_platform = utils::get_platform()?;

    let scope_str = format!("{scope:?}").to_lowercase();

    for hook in all_hooks {
        if hook.action.when != when {
            continue;
        }

        if let Some(platforms) = &hook.platforms
            && !utils::is_platform_compatible(&current_platform, platforms)
        {
            continue;
        }

        if !hook.trigger.operation.is_empty()
            && !hook.trigger.operation.iter().any(|op| op == operation)
        {
            continue;
        }

        if trigger_matches_modified_files(
            &hook.trigger,
            modified_files,
            modified_packages
        ) && triggered_hooks.insert(hook.name.clone())
        {
            if !hook.is_builtin
                && !hook.from_verified_package
                && !is_hook_trusted(&hook, as_root)?
            {
                println!("Skipping untrusted hook: {}", hook.name);
                continue;
            }

            println!(
                "{} Running global hook: {} ({})",
                "::".blue().bold(),
                hook.name.cyan(),
                hook.description.dimmed()
            );

            #[cfg(target_os = "linux")]
            let mut command = {
                let sysroot = zoi_core::sysroot::get_sysroot();
                if let Some(root) = sysroot {
                    let mut envs = HashMap::new();
                    envs.insert("ZOI_SCOPE".to_string(), scope_str.clone());
                    // Hooks usually expect a basic PATH inside the root
                    envs.insert(
                        "PATH".to_string(),
                        "/usr/bin:/bin:/usr/sbin:/sbin".to_string()
                    );

                    // Run through a shell inside the root so multi-line
                    // scripts (e.g. the icon-cache hook with `if`/`for`) and
                    // quoted commands (e.g. ldconfig's absolute path) work
                    // exactly like they do on the host path below.
                    zoi_sandbox::wrap_command_in_root(
                        &root,
                        Path::new("/bin/bash"),
                        &["-c".to_string(), hook.action.exec.clone()],
                        &envs,
                        &[], // No extra binds for standard hooks
                        false
                    )?
                } else {
                    let mut c = Command::new("bash");
                    c.arg("-c").arg(&hook.action.exec);
                    c.env("ZOI_SCOPE", &scope_str);
                    c
                }
            };

            #[cfg(not(target_os = "linux"))]
            let mut command = {
                let mut c = if cfg!(target_os = "windows") {
                    let mut cmd = Command::new("pwsh");
                    cmd.arg("-Command").arg(&hook.action.exec);
                    cmd
                } else {
                    let mut cmd = Command::new("bash");
                    cmd.arg("-c").arg(&hook.action.exec);
                    cmd
                };
                c.env("ZOI_SCOPE", &scope_str);
                c
            };

            let status = command.status()?;

            if !status.success() {
                eprintln!(
                    "{}: Global hook '{}' failed.",
                    "Warning".yellow().bold(),
                    hook.name
                );
            }
        }
    }

    Ok(())
}
