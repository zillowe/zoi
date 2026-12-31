use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use colored::Colorize;
use glob::Pattern;
use serde::{Deserialize, Serialize};
use zoi_core::{sysroot, types, utils};
use zoi_resolver::local;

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
    /// Whether the hook also runs in the environment of a pure build
    /// (`zoi package build --pure`), once the build dependencies are
    /// installed there: for hooks that make what programs need to work, such
    /// as compiled `GSettings` schemas.
    #[serde(default)]
    pub pure: bool,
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
    pub exec: String,
    /// Whether it gets the network. Without it, it has none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
    /// Whether it gets the `/tmp` of the system. Without it, it has one of
    /// its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared_tmp: bool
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

/// The version directories the packages in the store at `store_root` are
/// installed from, of those packages that bundle hooks.
///
/// Older versions kept for a rollback, and what an uninstalled package left
/// behind, are not among them. Sorted by package, so which of two packages
/// wins with a hook of the same name does not depend on the directory order.
fn installed_version_dirs(store_root: &Path) -> Vec<PathBuf> {
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();
        dirs
    };
    let mut found = Vec::new();
    for package_dir in subdirs(store_root) {
        // Few packages have hooks: only their manifests are looked for.
        if !subdirs(&package_dir)
            .iter()
            .any(|dir| dir.join("hooks").is_dir())
        {
            continue;
        }
        let mut seen = HashSet::new();
        for manifest in local::installed_manifest_paths(&package_dir) {
            // Sub-packages share a directory, which `latest` links to.
            if let Some(dir) = manifest.parent()
                && let Ok(dir) = fs::canonicalize(dir)
                && seen.insert(dir.clone())
            {
                found.push(dir);
            }
        }
    }
    found
}

/// Where the hooks of a directory come from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HookSource {
    /// The system's or the user's hooks directory.
    Configured,
    /// An installed package, with whether its signature verified.
    Package {
        /// Whether its archive's signature verified.
        verified: bool
    }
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
/// Of a package, only the installed version's hooks are loaded, and they never
/// replace a builtin hook of the same name. One in the system hooks directory
/// replaces either, and one in the user hooks directory replaces them all.
///
/// # Errors
///
/// Returns an error if a hooks directory cannot be determined or created.
pub fn load_hooks_for_privilege(as_root: bool) -> Result<Vec<GlobalHook>> {
    load_hooks(as_root, false)
}

/// Does the work of [`load_hooks_for_privilege`], or with `pure` loads those
/// for the environment of a pure build ([`run_pure_hooks`]): the hooks marked
/// for it, among the builtin ones and those of the packages in its store.
///
/// # Errors
///
/// Returns an error if a hooks directory cannot be determined or created.
fn load_hooks(as_root: bool, pure: bool) -> Result<Vec<GlobalHook>> {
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

    let builtin_names: HashSet<String> = hook_map.keys().cloned().collect();

    // A later hook replaces an earlier one of the same name.
    let mut dirs = Vec::new();

    let store_scopes: &[types::Scope] = if as_root || pure {
        &[types::Scope::System]
    } else {
        &[
            types::Scope::System,
            types::Scope::User,
            types::Scope::Project
        ]
    };

    // The hooks installed packages bundle: {id}-{name}/{version}/hooks/
    for &scope in store_scopes {
        let Ok(store_root) = utils::get_store_base_dir(scope) else {
            continue;
        };
        for version_dir in installed_version_dirs(&store_root) {
            let hooks_dir = version_dir.join("hooks");
            if hooks_dir.is_dir() {
                let verified =
                    package_signature_verified(&version_dir, as_root);
                dirs.push((hooks_dir, HookSource::Package { verified }));
            }
        }
    }
    if !pure {
        dirs.push((get_system_hooks_dir()?, HookSource::Configured));
        if !as_root {
            dirs.push((get_user_hooks_dir()?, HookSource::Configured));
        }
    }

    for (dir, source) in dirs {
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
                    if let HookSource::Package { verified } = source {
                        if builtin_names.contains(&hook.name) {
                            continue;
                        }
                        hook.from_verified_package = verified;
                    }
                    hook_map.insert(hook.name.clone(), hook);
                }
            }
        }
    }

    let mut hooks: Vec<GlobalHook> = hook_map
        .into_values()
        .filter(|hook| hook.pure || !pure)
        .collect();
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
fn normalized_relative_path(
    file: &str,
    sysroot: Option<&Path>,
    home: Option<&Path>
) -> String {
    let without_placeholder = utils::strip_staging_placeholder(file);
    let mut owned = PathBuf::from(&without_placeholder);
    // Map old expanded-absolute home records back to home-relative form so
    // placeholder triggers keep matching them (e.g.
    // `/home/user/.local/...` -> `.local/...`).
    if owned.is_absolute()
        && let Some(home) = home
        && let Ok(stripped) = owned.strip_prefix(home)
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

    utils::with_forward_slashes(&relative_file.to_string_lossy())
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

/// Normalizes a hook trigger path.
fn normalized_hook_path(path: &str) -> String {
    utils::with_forward_slashes(path)
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

/// Checks if a hook trigger matches any of the modified files or packages.
pub fn trigger_matches_modified_files(
    trigger: &HookTrigger,
    modified_files: &[String],
    modified_packages: &[String]
) -> bool {
    trigger_matched_paths(trigger, modified_files, modified_packages).is_some()
}

/// The files of `modified_files` that `trigger` matches, as the hook sees
/// them (see [`hook_visible_path`]), or `None` when the trigger matches
/// neither a file nor a package.
///
/// A trigger that only matched by package name gives an empty list.
#[must_use]
pub fn trigger_matched_paths(
    trigger: &HookTrigger,
    modified_files: &[String],
    modified_packages: &[String]
) -> Option<Vec<String>> {
    let sysroot = sysroot::get_sysroot();
    let home = utils::get_user_home();
    // Once for all files: a large transaction has 100,000 of them.
    let compiled = CompiledTrigger::new(trigger);

    let package_matched = modified_packages.iter().any(|pkg| {
        trigger.packages.iter().any(|pattern| pkg == pattern)
            // Backward compatibility: some hooks might use 'paths' for
            // package names
            || trigger.paths.iter().any(|pattern| pkg == pattern)
    });

    let matched: Vec<String> = modified_files
        .iter()
        .filter(|file| {
            compiled.matches(
                file,
                &normalized_relative_path(
                    file,
                    sysroot.as_deref(),
                    home.as_deref()
                )
            )
        })
        .map(|file| hook_visible_path(file, sysroot.as_deref()))
        .collect();

    (package_matched || !matched.is_empty()).then_some(matched)
}

/// A trigger's directories and path globs, prepared once and then matched
/// against each file of a transaction.
struct CompiledTrigger {
    /// The directories, relative to the root, without a trailing slash.
    dirs: Vec<String>,
    /// Every form of the path globs a recorded file can match.
    patterns: Vec<Pattern>
}

impl CompiledTrigger {
    /// Prepares `trigger`. A glob that is not valid never matches.
    fn new(trigger: &HookTrigger) -> Self {
        // Paths ending in / are directory triggers too (Arch style).
        let dirs = trigger
            .dirs
            .iter()
            .chain(trigger.paths.iter().filter(|path| path.ends_with('/')))
            .map(|dir| {
                normalized_hook_path(&utils::strip_staging_placeholder(dir))
            })
            .filter(|dir| !dir.is_empty())
            .collect();

        let mut patterns = Vec::new();
        for path_pattern in &trigger.paths {
            // Hook authors may write absolute globs (e.g.
            // `/usr/share/fonts/**`) while modified files normalize to
            // sysroot-relative form (e.g. `usr/share/fonts/...`). Normalize
            // the pattern the same way so both styles match. Triggers use
            // the same `${usrroot}`/`${usrhome}` placeholders as `zcp`
            // destinations; installed files are recorded with those
            // placeholders, while older manifests may hold expanded
            // absolute paths - so try stripped, normalized, and
            // location-expanded forms.
            let placeholder_stripped =
                utils::strip_staging_placeholder(path_pattern);
            // Expanded against the canonical locations (sysroot, home) so
            // placeholder triggers also match old expanded-absolute
            // manifests and vice versa.
            let location_expanded =
                utils::expand_staging_root_placeholders(path_pattern);
            let mut candidates = vec![path_pattern.clone()];
            for extra in [
                normalized_hook_path(path_pattern),
                normalized_hook_path(&placeholder_stripped),
                normalized_hook_path(&location_expanded),
                location_expanded
            ] {
                if !candidates.contains(&extra) {
                    candidates.push(extra);
                }
            }
            patterns.extend(
                candidates
                    .iter()
                    .filter_map(|candidate| Pattern::new(candidate).ok())
            );
        }
        Self { dirs, patterns }
    }

    /// Whether the modified `file`, whose path relative to the root is
    /// `relative_file`, is in one of the directories or matches a glob.
    fn matches(&self, file: &str, relative_file: &str) -> bool {
        self.dirs.iter().any(|dir| {
            relative_file
                .strip_prefix(dir.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }) || self.patterns.iter().any(|pattern| {
            pattern.matches(relative_file) || pattern.matches(file)
        })
    }
}

/// A recorded file path as a hook sees it: an absolute path in the root the
/// hook runs in.
///
/// Files under the root (`${usrroot}/usr/lib/libfoo.so`, or an absolute
/// path inside the sysroot) become `/usr/lib/libfoo.so`, since hooks run
/// inside the sysroot. Files under the home directory (`${usrhome}/...`)
/// are expanded to the home directory. Other paths are kept as they are.
#[must_use]
pub fn hook_visible_path(file: &str, sysroot: Option<&Path>) -> String {
    let in_root = |rest: &str| format!("/{}", rest.trim_start_matches('/'));
    if let Some(rest) = file.strip_prefix("${usrroot}") {
        return in_root(rest);
    }
    if let Some(rest) = file.strip_prefix("${usrhome}") {
        return match utils::get_user_home() {
            Some(home) => home
                .join(rest.trim_start_matches('/'))
                .to_string_lossy()
                .into_owned(),
            None => in_root(rest)
        };
    }
    if let Some(root) = sysroot
        && let Ok(rest) = Path::new(file).strip_prefix(root)
    {
        return in_root(&rest.to_string_lossy());
    }
    file.to_string()
}

/// What one kind of operation changed in a transaction, matched against
/// hook triggers: the files and the names of the packages it installed,
/// upgraded or removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookTargets {
    /// `install`, `upgrade` or `remove`, as `trigger.operation` names it.
    pub operation: String,
    /// The files (as recorded in the packages' manifests).
    pub files: Vec<String>,
    /// The package names.
    pub packages: Vec<String>
}

/// What a triggered hook is run with: every path of the transaction it
/// matched and the operations that matched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookMatch {
    /// The matched paths as the hook sees them, sorted and deduplicated.
    pub paths: Vec<String>,
    /// The operations whose targets matched, sorted and deduplicated.
    pub operations: Vec<String>
}

impl HookMatch {
    /// The hook's standard input: one path per line, each ending with a
    /// newline (empty when only package names matched).
    #[must_use]
    pub fn stdin(&self) -> String {
        self.paths.iter().fold(String::new(), |mut out, path| {
            out.push_str(path);
            out.push('\n');
            out
        })
    }
}

/// Whether `hook` is triggered by `targets` (every operation of one
/// transaction, or of several deferred into one run), and with what.
///
/// `trigger.operation` filters each target by its operation; the paths of
/// all matching targets are merged.
#[must_use]
pub fn match_hook(
    hook: &GlobalHook,
    targets: &[HookTargets]
) -> Option<HookMatch> {
    let mut paths = std::collections::BTreeSet::new();
    let mut operations = std::collections::BTreeSet::new();
    for target in targets {
        if !hook.trigger.operation.is_empty()
            && !hook.trigger.operation.contains(&target.operation)
        {
            continue;
        }
        if let Some(matched) = trigger_matched_paths(
            &hook.trigger,
            &target.files,
            &target.packages
        ) {
            paths.extend(matched);
            operations.insert(target.operation.clone());
        }
    }
    (!operations.is_empty()).then(|| HookMatch {
        paths: paths.into_iter().collect(),
        operations: operations.into_iter().collect()
    })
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
/// upgraded, before any of their files change: each triggered hook once,
/// with every matched path (see [`run_global_hooks`]).
///
/// A hook that fails does not keep the others from running. Returns those
/// that did, for the command to fail with once it is done.
///
/// # Errors
///
/// Returns an error if loading hooks or getting the current platform fails.
pub fn run_pre_transaction_hooks(
    manifests: &[&types::InstallManifest],
    operation: &str,
    scope: types::Scope
) -> Result<Vec<String>> {
    let (files, packages) = pre_transaction_targets(manifests);
    run_global_hooks(
        HookWhen::PreTransaction,
        &[HookTargets {
            operation: operation.to_string(),
            files,
            packages
        }],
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

/// What is trusted of a hook: its command, and what it may use besides.
fn trusted_text(action: &HookAction) -> String {
    let mut text = action.exec.clone();
    if action.network {
        text.push_str("\nnetwork: true");
    }
    if action.shared_tmp {
        text.push_str("\nshared_tmp: true");
    }
    text
}

/// Checks if a hook is trusted by comparing its hash against the trusted
/// database, and asks about one that is not. What it does is only shown to
/// somebody who can answer.
fn is_hook_trusted(hook: &GlobalHook, as_root: bool) -> Result<bool> {
    let hash = zoi_core::hash::calculate_string_hash(
        &trusted_text(&hook.action),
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

    if trusted.get(&hook.name) == Some(&hash) {
        return Ok(true);
    }

    if !utils::can_ask() {
        return Ok(false);
    }

    println!(
        "\n{}: Untrusted global hook detected: {}",
        "SECURITY WARNING".yellow().bold(),
        hook.name.cyan()
    );
    println!("Description: {}", hook.description);
    println!("Execution: {}", hook.action.exec.dimmed());
    if hook.action.network {
        println!("It uses the network.");
    }
    if hook.action.shared_tmp {
        println!("It uses the shared /tmp.");
    }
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

/// Runs every global hook `when` that `targets` trigger, each exactly once.
///
/// `targets` holds what the whole transaction changed, one entry per
/// operation (or what several transactions changed, when one command
/// defers their hooks to its end): a hook triggered by several packages
/// or operations still runs once, after (or before) all of them.
///
/// A hook runs through `bash -c` (`pwsh -Command` on Windows), inside the
/// sysroot when there is one, with:
///
/// - on standard input, every path of the transaction its trigger matched, one
///   per line (each line ends with a newline), sorted and deduplicated, as
///   absolute paths in the root the hook runs in (`/usr/lib/libfoo.so`); empty
///   when only package names matched,
/// - `ZOI_HOOK_PATH_COUNT`: how many paths are on standard input,
/// - `ZOI_HOOK_OPERATIONS`: the operations that matched (`install`, `upgrade`,
///   `remove`), space-separated,
/// - `ZOI_HOOK_WHEN`: `PreTransaction` or `PostTransaction`,
/// - `ZOI_SCOPE`: `user`, `system` or `project`,
/// - `ZOI_KERNEL_PIPELINE=1` in system scope: Zoi's kernel pipeline (module
///   index, kernel images in `/boot`, initramfs, boot entries) runs after the
///   `PostTransaction` hooks, so a hook doing that work itself (a
///   distribution's initramfs hook) can leave it to Zoi.
///
/// A hook that fails does not keep the others from running. Returns those
/// that did, for the command to fail with once it is done.
///
/// # Errors
///
/// Returns an error if loading hooks or getting the current platform fails.
pub fn run_global_hooks(
    when: HookWhen,
    targets: &[HookTargets],
    scope: types::Scope
) -> Result<Vec<String>> {
    run_global_hooks_once(when, targets, scope, &mut HashSet::new())
}

/// [`run_global_hooks`], skipping the hooks named in `already_ran` and
/// adding the ones it runs: a command made of several transactions runs
/// each `PreTransaction` hook once, before the first transaction that
/// triggers it.
///
/// A hook that fails does not keep the others from running. Returns those
/// that did, for the command to fail with once it is done.
///
/// # Errors
///
/// Returns an error if loading hooks or getting the current platform fails.
pub fn run_global_hooks_once<S: std::hash::BuildHasher>(
    when: HookWhen,
    targets: &[HookTargets],
    scope: types::Scope,
    already_ran: &mut HashSet<String, S>
) -> Result<Vec<String>> {
    if targets
        .iter()
        .all(|t| t.files.is_empty() && t.packages.is_empty())
    {
        return Ok(Vec::new());
    }
    let hooks = load_hooks_for_privilege(utils::is_effective_root())?;
    run_matching_hooks(&hooks, when, targets, scope, already_ran)
}

/// Runs those of `hooks` that `targets` trigger (see [`run_global_hooks`]
/// and [`run_global_hooks_once`]), each once; `hooks` are what
/// [`load_all_hooks`] loaded. Returns the hooks that failed; the others run
/// all the same.
///
/// # Errors
///
/// Returns an error if getting the current platform or checking a hook's
/// trust fails.
pub fn run_matching_hooks<S: std::hash::BuildHasher>(
    hooks: &[GlobalHook],
    when: HookWhen,
    targets: &[HookTargets],
    scope: types::Scope,
    already_ran: &mut HashSet<String, S>
) -> Result<Vec<String>> {
    let as_root = utils::is_effective_root();
    let current_platform = utils::get_platform()?;
    let _umask = zoi_core::umask::SystemUmask::for_scope(scope);
    let mut failed = Vec::new();

    for hook in hooks {
        if hook.action.when != when || already_ran.contains(&hook.name) {
            continue;
        }

        if let Some(platforms) = &hook.platforms
            && !utils::is_platform_compatible(&current_platform, platforms)
        {
            continue;
        }

        let Some(matched) = match_hook(hook, targets) else {
            continue;
        };
        already_ran.insert(hook.name.clone());

        if !hook.is_builtin
            && !hook.from_verified_package
            && !is_hook_trusted(hook, as_root)?
        {
            if utils::can_ask() {
                println!("Skipping untrusted hook: {}", hook.name);
            } else {
                println!(
                    "Skipping untrusted hook: {}. It is not from a package \
                     with a verified signature, and nobody could be asked: \
                     Zoi asks in a terminal.",
                    hook.name
                );
            }
            continue;
        }

        match run_hook(hook, &matched, when, scope, false) {
            Ok(None) => {}
            Ok(Some(status)) if status.success() => {}
            Ok(Some(status)) => {
                failed.push(format!("global hook '{}' ({status})", hook.name));
            }
            Err(e) => {
                failed.push(format!("global hook '{}': {e:#}", hook.name));
            }
        }
    }

    Ok(failed)
}

/// Runs the `PostTransaction` hooks marked `pure: true` that `targets`
/// trigger, each once, in the environment of a pure build (the sysroot).
///
/// Only builtin hooks and those of the packages installed there count, not
/// the ones of the machine it is built on. They run as the build does, with
/// neither the host's devices nor its settings, so nobody is asked whether to
/// trust them.
///
/// One that fails is reported and does not stop the build, as after a
/// transaction.
///
/// # Errors
///
/// Returns an error if the store of the environment or the current platform
/// cannot be determined.
pub fn run_pure_hooks(targets: &[HookTargets]) -> Result<()> {
    let current_platform = utils::get_platform()?;
    for hook in load_hooks(false, true)? {
        if hook.action.when != HookWhen::PostTransaction
            || hook.platforms.as_ref().is_some_and(|platforms| {
                !utils::is_platform_compatible(&current_platform, platforms)
            })
        {
            continue;
        }
        let Some(matched) = match_hook(&hook, targets) else {
            continue;
        };
        let failure = match run_hook(
            &hook,
            &matched,
            HookWhen::PostTransaction,
            types::Scope::System,
            true
        ) {
            Ok(None) => continue,
            Ok(Some(status)) if status.success() => continue,
            Ok(Some(status)) => status.to_string(),
            Err(e) => format!("{e:#}")
        };
        eprintln!(
            "{}: Global hook '{}' failed in the build environment \
             ({failure}). The build goes on without what it makes.",
            "Warning".yellow().bold(),
            hook.name
        );
    }
    Ok(())
}

/// Runs the command of `hook`, which `matched` triggered, and waits for it.
/// With `pure` it runs in the sysroot as a build does. `None` when it cannot
/// run there yet.
///
/// # Errors
///
/// Returns an error if the command cannot be started.
fn run_hook(
    hook: &GlobalHook,
    matched: &HookMatch,
    when: HookWhen,
    scope: types::Scope,
    pure: bool
) -> Result<Option<std::process::ExitStatus>> {
    println!(
        "{} Running global hook: {} ({})",
        "::".blue().bold(),
        hook.name.cyan(),
        hook.description.dimmed()
    );

    let mut envs = HashMap::new();
    envs.insert("ZOI_SCOPE".to_string(), scope.to_string());
    envs.insert(
        "ZOI_HOOK_WHEN".to_string(),
        match when {
            HookWhen::PreTransaction => "PreTransaction",
            HookWhen::PostTransaction => "PostTransaction"
        }
        .to_string()
    );
    envs.insert(
        "ZOI_HOOK_PATH_COUNT".to_string(),
        matched.paths.len().to_string()
    );
    envs.insert(
        "ZOI_HOOK_OPERATIONS".to_string(),
        matched.operations.join(" ")
    );
    if scope == types::Scope::System {
        envs.insert("ZOI_KERNEL_PIPELINE".to_string(), "1".to_string());
    }

    let access = crate::isolate::Access {
        network: hook.action.network,
        shared_tmp: hook.action.shared_tmp
    };
    crate::isolate::command(&hook.action.exec, envs, access, pure)?
        .map(|mut command| run_with_stdin(&mut command, &matched.stdin()))
        .transpose()
}

/// Runs the hook `command` with `input` on its standard input and waits for
/// it. Closing the terminal or Ctrl+C does not end it.
///
/// The input is written from another thread, so a hook that never reads
/// it (or reads only part of it) cannot block on a full pipe; one that
/// exits without reading it is not an error. The writer is not waited for:
/// a process the hook left running could hold the pipe open.
///
/// # Errors
///
/// Returns an error if the command cannot be started or waited for.
fn run_with_stdin(
    command: &mut Command,
    input: &str
) -> Result<std::process::ExitStatus> {
    use std::io::Write as _;

    command.stdin(std::process::Stdio::piped());
    let input = input.to_string();
    zoi_core::screen::suspend(|| {
        let mut child = zoi_core::process::outlive_terminal(command).spawn()?;
        let stdin = child.stdin.take();
        std::thread::spawn(move || {
            if let Some(mut stdin) = stdin {
                // A hook that does not read its input closes the pipe early.
                let _ = stdin.write_all(input.as_bytes());
            }
        });
        Ok(child.wait()?)
    })
}
