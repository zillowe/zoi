use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use serde_yaml::{Mapping, Value};

use crate::sysroot::apply_sysroot;
use crate::types::{Config, Registry, RepoConfig};
use crate::utils::{
    FileCache, FileStamp, get_db_root, get_user_config_dir, get_user_data_dir,
    lists_root
};

/// Returns the default registry URL for Zoi.
///
/// This is typically hardcoded or provided via an environment variable during
/// the build.
pub fn get_default_registry() -> String {
    option_env!("ZOI_DEFAULT_REGISTRY")
        .unwrap_or("community")
        .to_string()
}

/// Whether two Git URLs name the same repository: compared without a
/// trailing `/` or `.git`, ignoring case.
#[must_use]
pub fn same_git_url(a: &str, b: &str) -> bool {
    let normalize = |url: &str| {
        url.trim()
            .trim_end_matches('/')
            .trim_end_matches(".git")
            .to_ascii_lowercase()
    };
    normalize(a) == normalize(b)
}

/// Returns the built-in PGP authorities for the default registry.
pub fn get_builtin_authorities() -> Vec<String> {
    let auth_str = option_env!("ZOI_BUILTIN_AUTHORITIES").unwrap_or_default();
    if auth_str.is_empty() {
        Vec::new()
    } else {
        auth_str.split(',').map(ToString::to_string).collect()
    }
}

/// Whether `url` is the official registry's Git URL: the one built into this
/// Zoi (`ZOI_DEFAULT_REGISTRY`) or the built-in `set` registry's.
#[must_use]
pub fn is_official_registry_url(url: &str) -> bool {
    same_git_url(url, &get_default_registry())
        || crate::builtin::registry::get_set()
            .ok()
            .flatten()
            .is_some_and(|set| same_git_url(url, &set.git))
}

/// Adds the authorities built into this Zoi to `reg` when it is the official
/// registry, however it was configured (`zoi sync set <url>`, or a saved
/// entry that has fewer keys): a saved list only adds keys,
/// so the official registry's commits are always checked.
pub fn apply_builtin_authorities(reg: &mut Registry) {
    if !is_official_registry_url(&reg.url) {
        return;
    }
    let builtin = get_builtin_authorities();
    let authorities = reg.authorities.get_or_insert_with(Vec::new);
    for key in builtin {
        let known = authorities.iter().any(|a| {
            a.replace(' ', "")
                .eq_ignore_ascii_case(&key.replace(' ', ""))
        });
        if !known {
            authorities.push(key);
        }
    }
    if authorities.is_empty() {
        reg.authorities = None;
    }
}

/// The package managers `zoi sync` detected on this machine. Kept in the
/// cache directory, apart from the configuration, so detection never
/// overwrites what the user configured.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct DetectedPackageManagers {
    /// The system's own package manager, if one was found.
    #[serde(default)]
    pub native: Option<String>,
    /// Every package manager found on the system.
    #[serde(default)]
    pub available: Vec<String>
}

/// Where [`DetectedPackageManagers`] is stored.
fn get_detected_package_managers_path() -> Result<PathBuf> {
    Ok(crate::utils::get_user_cache_dir()?.join("package-managers.yaml"))
}

/// Reads what the last `zoi sync` detected, if it ran.
fn read_detected_package_managers() -> Option<DetectedPackageManagers> {
    let path = get_detected_package_managers_path().ok()?;
    let content = fs::read_to_string(path).ok()?;
    serde_yaml::from_str(&content).ok()
}

/// Records the package managers detected on this machine (see
/// [`DetectedPackageManagers`]).
///
/// # Errors
///
/// Returns an error if the cache file cannot be written.
pub fn write_detected_package_managers(
    detected: &DetectedPackageManagers
) -> Result<()> {
    let path = get_detected_package_managers_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_yaml::to_string(detected)?)?;
    crate::utils::invalidate_run_caches();
    Ok(())
}

/// The value of top-level `key` as configured, project before user before
/// system, without merging the rest of the configuration. Cheap enough to
/// call while parsing every recipe.
fn configured_value(key: &str) -> Option<Value> {
    let paths = [
        get_project_config_path().ok().flatten(),
        get_user_config_path().ok(),
        Some(get_system_config_path())
    ];
    paths.into_iter().flatten().find_map(|path| {
        read_yaml_value(&path)
            .ok()?
            .get(key)
            .filter(|v| !v.is_null())
            .cloned()
    })
}

/// The system package manager `native:` dependencies and recipes use: the
/// configured `native_package_manager`, or the detected one.
#[must_use]
pub fn native_package_manager() -> Option<String> {
    configured_value("native_package_manager")
        .and_then(|v| v.as_str().map(ToString::to_string))
        .filter(|s| !s.is_empty())
        .or_else(crate::utils::get_native_package_manager)
}

/// Whether Zoi may install dependencies through `manager`: always, unless
/// `package_managers` is configured, in which case only the managers it
/// lists (`apt` and `apt-get`, `dnf` and `yum`, `xbps` and `xbps-install`
/// name the same manager).
#[must_use]
pub fn package_manager_allowed(manager: &str) -> bool {
    let Some(list) = configured_value("package_managers")
        .and_then(|v| serde_yaml::from_value::<Vec<String>>(v).ok())
    else {
        return true;
    };
    let family = |name: &str| -> &'static [&'static str] {
        match name {
            "apt" | "apt-get" => &["apt", "apt-get"],
            "dnf" | "yum" => &["dnf", "yum"],
            "xbps" | "xbps-install" => &["xbps", "xbps-install"],
            _ => &[]
        }
    };
    let same = |a: &str, b: &str| a == b || family(a).contains(&b);
    list.iter().any(|configured| {
        same(manager, configured)
            || (configured == "native"
                && native_package_manager()
                    .is_some_and(|native| same(manager, &native)))
    })
}

/// Returns the path to the system-wide configuration file.
fn get_system_config_path() -> PathBuf {
    crate::utils::get_system_config_dir().join("config.yaml")
}

/// Returns the path to the user-specific configuration file.
fn get_user_config_path() -> Result<PathBuf> {
    Ok(get_user_config_dir()?.join("config.yaml"))
}

/// The `jobs` and `download_jobs` settings of the machine Zoi runs on,
/// ignoring any sysroot. A file that is not valid counts as empty: the
/// defaults do for it, and the target's own configuration was read.
fn host_job_settings() -> (Option<usize>, Option<usize>) {
    let read = |dir: PathBuf| {
        read_config_from_path(&dir.join("config.yaml")).unwrap_or_default()
    };
    let system = read(crate::utils::get_host_system_config_dir());
    let user = if system.policy.jobs_unoverridable {
        Config::default()
    } else {
        crate::utils::get_host_user_config_dir()
            .map(read)
            .unwrap_or_default()
    };
    (
        user.jobs.or(system.jobs),
        user.download_jobs.or(system.download_jobs)
    )
}

/// Returns the path to the project-local configuration file; `None` when the
/// current directory was deleted.
///
/// # Errors
///
/// Returns an error if the current directory cannot be determined.
pub fn get_project_config_path() -> Result<Option<PathBuf>> {
    Ok(crate::utils::current_dir_if_any()?.map(|dir| {
        apply_sysroot(dir.join(".zoi"))
            .join("pkgs")
            .join("config.yaml")
    }))
}

/// Returns the path to the directory where git repositories are cloned.
fn get_git_root() -> Result<PathBuf> {
    Ok(get_user_data_dir()?.join("pkgs").join("git"))
}

/// Where the last verified remote policy is kept. With Zoi's data, not its
/// cache: clearing the cache must not lift the policy.
fn get_remote_policy_cache_path() -> PathBuf {
    crate::utils::get_system_data_dir().join("policy.cache.yaml")
}

/// Reads a YAML value from the specified path.
///
/// The parsed value is reused for the run while the file is unchanged (see
/// [`FileCache`]): [`configured_value`] runs for every recipe evaluated.
fn read_yaml_value(path: &Path) -> Result<Value> {
    /// Parsed YAML files, by path.
    static YAML_VALUES: FileCache<Value> = FileCache::new();
    YAML_VALUES.get_or_load(path, || {
        if !path.exists() {
            return Ok(Value::Null);
        }
        let content = fs::read_to_string(path)?;
        serde_yaml::from_str(&content).map_err(Into::into)
    })
}

/// `value` without the keys that have no value (`jobs:`), at any depth: such
/// a key counts as not set.
pub(crate) fn without_nulls(value: Value) -> Value {
    match value {
        Value::Mapping(map) => Value::Mapping(
            map.into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, without_nulls(value)))
                .collect()
        ),
        other => other
    }
}

/// Reads the configuration file at `path` as written, without the keys that
/// have no value. A missing or empty file is an empty table.
fn read_config_value(path: &Path) -> Result<Value> {
    let value = read_yaml_value(path)
        .with_context(|| format!("{} is not valid", path.display()))?;
    match without_nulls(value) {
        Value::Null => Ok(Value::Mapping(Mapping::new())),
        value => Ok(value)
    }
}

/// The configuration `value`, read from the file at `path`, stands for.
fn parse_config(path: &Path, value: &Value) -> Result<Config> {
    serde_yaml::from_value(value.clone()).with_context(|| {
        format!("{} is not valid (see 'zoi config check')", path.display())
    })
}

/// Reads a Zoi configuration from the specified path.
fn read_config_from_path(path: &Path) -> Result<Config> {
    parse_config(path, &read_config_value(path)?)
}

/// The settings a project's `config.yaml` may not have: where packages come
/// from, and which are trusted. The file comes with the project's checkout,
/// so whoever wrote the project would decide it for the user.
///
/// `git_repos` is not one of them: those of a project the user approved are
/// added to the configured ones.
pub const PROJECT_IGNORED_KEYS: [&str; 6] = [
    "default_registry",
    "added_registries",
    "pkg_dirs",
    "cache_mirrors",
    "policy",
    "remote_policy"
];

/// Whether [`warn_once`] stays silent.
static WARNINGS_SILENCED: AtomicBool = AtomicBool::new(false);

/// Prints no warnings about the configuration in this process: for commands
/// the shell runs at every prompt or key press.
pub fn silence_warnings() {
    WARNINGS_SILENCED.store(true, Ordering::Relaxed);
}

/// Prints a warning about the configuration, once per process: the files
/// are read many times during a run.
pub(crate) fn warn_once(message: &str) {
    /// What was printed.
    static SEEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    if WARNINGS_SILENCED.load(Ordering::Relaxed) {
        return;
    }
    let mut seen = SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.insert(message.to_string()) {
        eprintln!("{} {message}", "Warning:".yellow());
    }
}

/// Whether the project in the current directory may add the Git repositories
/// its configuration at `path` lists: the user approved it with this file.
/// Says so when it may not.
fn project_git_repos_allowed(path: &Path) -> bool {
    if crate::project_trust::projects_ignored() {
        return false;
    }
    let root = Path::new(".");
    let approved = fs::read(path).is_ok_and(|content| {
        crate::project_trust::is_config_approved(root, &content)
            .unwrap_or(false)
    });
    if !approved {
        let advice = if root.join("zoi.lua").is_file() {
            "the project is not approved with this file. Run 'zoi env allow' \
             if you trust it."
        } else {
            "only a project with a zoi.lua can be approved to add them."
        };
        warn_once(&format!(
            "ignoring 'git_repos' in {}: {advice}",
            path.display()
        ));
    }
    approved
}

/// The name a Git repository is cloned under: the last part of its `url`.
#[must_use]
pub fn git_repo_name(url: &str) -> &str {
    url.trim_end_matches('/')
        .split('/')
        .next_back()
        .unwrap_or_default()
        .trim_end_matches(".git")
}

/// Reads the project's configuration at `path`: as written and parsed, both
/// without [`PROJECT_IGNORED_KEYS`]. One that is not valid is ignored as a
/// whole, so a checkout cannot stop Zoi from working.
fn read_project_config(path: &Path) -> (Value, Config) {
    let read = || -> Result<(Value, Config)> {
        let mut value = read_config_value(path)?;
        if let Value::Mapping(map) = &mut value {
            for key in PROJECT_IGNORED_KEYS {
                if map.remove(Value::from(key)).is_some() {
                    warn_once(&format!(
                        "ignoring '{key}' in {}: a project cannot choose \
                         registries, package sources, keys or policy. Set it \
                         in your own configuration if you trust it.",
                        path.display()
                    ));
                }
            }
            if map.contains_key("git_repos") && !project_git_repos_allowed(path)
            {
                map.remove("git_repos");
            }
        }
        let config = parse_config(path, &value)?;
        Ok((value, config))
    };
    read().unwrap_or_else(|e| {
        warn_once(&format!("ignoring the project's configuration: {e:#}"));
        (Value::Mapping(Mapping::new()), Config::default())
    })
}

/// The registries of the project a command was started for (see
/// [`set_project_registries`]).
static PROJECT_REGISTRIES: Mutex<Vec<Registry>> = Mutex::new(Vec::new());

/// Makes `registries`, which a project's `zoi.lua` declares, available as
/// `#handle@repo/name` for the rest of this process.
///
/// Only for a project the user approved. They are added after the configured
/// registries: one whose handle is already in use is left out, and none can
/// become the default registry.
pub fn set_project_registries(registries: Vec<Registry>) {
    *PROJECT_REGISTRIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = registries;
    crate::utils::invalidate_run_caches();
}

/// Adds the project's registries ([`set_project_registries`]) to `config`,
/// whose own registries are complete.
fn add_project_registries(config: &mut Config) {
    let registries = PROJECT_REGISTRIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for registry in registries {
        let same_url = config
            .default_registry
            .iter()
            .chain(&config.added_registries)
            .any(|r| {
                r.handle == registry.handle
                    && same_git_url(&r.url, &registry.url)
            });
        if same_url {
            continue;
        }
        if config.policy.added_registries_unoverridable {
            warn_once(&format!(
                "not using the project's registry '{}': the system's policy \
                 does not allow adding registries.",
                registry.handle
            ));
        } else if config
            .default_registry
            .iter()
            .chain(&config.added_registries)
            .any(|r| r.handle == registry.handle)
        {
            warn_once(&format!(
                "not using the project's registry '{}' ({}): another registry \
                 already has that name.",
                registry.handle, registry.url
            ));
        } else {
            config.added_registries.push(registry);
        }
    }
}

/// Loads and merges configuration from system, user, and project-local paths.
///
/// Zoi uses a hierarchical configuration model with the following precedence:
/// - System: (`/etc/zoi/config.yaml`) - Defines global machine policy.
/// - User: (`$XDG_CONFIG_HOME/zoi/config.yaml`) - Defines user preferences.
/// - Project: (`./.zoi/pkgs/config.yaml`) - Local overrides for a specific
///   project.
///
/// Policy Enforcement: If a field is marked as `unoverridable` in the
/// system-level policy, Zoi will ignore any overrides found in user or project
/// configs. A project's configuration never has a say in
/// [`PROJECT_IGNORED_KEYS`].
///
/// # Errors
///
/// Returns an error if the system's or the user's configuration, or the
/// cached remote policy, cannot be read or parsed: going on without them
/// would drop the policy they set.
///
/// The merged configuration is reused for the rest of the run while none of
/// the files it came from changed (see [`read_config_versioned`]).
pub fn read_config() -> Result<Config> {
    read_config_versioned().map(|(config, _)| config)
}

/// A merged configuration [`read_config`] keeps for the run.
struct CachedConfig {
    /// The paths of the files it was merged from, with their stamps then.
    /// The first [`config_input_paths`] entries are those paths; a last one
    /// may follow, the default registry's `repo.yaml`.
    inputs: Vec<(PathBuf, Option<FileStamp>)>,
    /// When the files were read.
    loaded_at: std::time::SystemTime,
    /// [`crate::utils::run_cache_generation`] when they were read.
    generation: u64,
    /// The merged configuration.
    config: Config
}

/// The merged configurations of this run, one per set of input paths (the
/// working directory, sysroot and environment decide those paths).
static CONFIG_CACHE: Mutex<Vec<CachedConfig>> = Mutex::new(Vec::new());

/// Where [`config_input_paths`] puts the database root.
const DB_ROOT_INPUT: usize = 5;

/// At most this many merged configurations are kept.
const CONFIG_CACHE_LIMIT: usize = 8;

/// The files [`read_config`] reads, plus the database root its fallback
/// `repo.yaml` lives under (part of the key, never stamped as a file).
fn config_input_paths() -> Result<Vec<PathBuf>> {
    Ok(vec![
        get_system_config_path(),
        get_user_config_path()?,
        get_project_config_path()?.unwrap_or_default(),
        get_remote_policy_cache_path(),
        get_detected_package_managers_path()?,
        get_db_root()?,
    ])
}

/// [`read_config`], with a token identifying the files it was merged from
/// and their state: two calls returning the same `Some` token returned the
/// same configuration, so callers can key their own run caches by it.
/// `None` when a file changed too recently for its state to be trusted.
///
/// # Errors
///
/// Returns an error if any of the configuration files cannot be read or parsed.
pub fn read_config_versioned() -> Result<(Config, Option<u64>)> {
    let paths = config_input_paths()?;
    let generation = crate::utils::run_cache_generation();
    {
        let cache = CONFIG_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = cache.iter().find(|entry| {
            entry.generation == generation
                && entry.inputs.len() >= paths.len()
                && entry.inputs.iter().zip(&paths).all(|((p, _), q)| p == q)
        }) && let Some(token) = inputs_token(&hit.inputs, hit.loaded_at)
        {
            return Ok((hit.config.clone(), Some(token)));
        }
    }

    let loaded_at = std::time::SystemTime::now();
    let mut inputs: Vec<(PathBuf, Option<FileStamp>)> = paths
        .iter()
        .map(|path| (path.clone(), FileStamp::of(path)))
        .collect();
    let config = read_config_uncached()?;
    if let Some(handle) = config
        .default_registry
        .as_ref()
        .map(|reg| reg.handle.as_str())
        .filter(|handle| !handle.is_empty())
        && let Some(db_root) = paths.last()
    {
        // Also the user's own, which comes first once it is there.
        let mut roots = vec![db_root.clone()];
        roots.extend(lists_root(handle).ok());
        roots.dedup();
        for root in roots {
            let repo_yaml = root.join(handle).join("repo.yaml");
            let stamp = FileStamp::of(&repo_yaml);
            inputs.push((repo_yaml, stamp));
        }
    }
    // Stamped before reading: a file changed meanwhile fails the check.
    let token = inputs_token(&inputs, loaded_at);
    if token.is_some() {
        let mut cache = CONFIG_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.retain(|entry| {
            entry.inputs.len() < paths.len()
                || !entry.inputs.iter().zip(&paths).all(|((p, _), q)| p == q)
        });
        if cache.len() >= CONFIG_CACHE_LIMIT {
            cache.remove(0);
        }
        cache.push(CachedConfig {
            inputs,
            loaded_at,
            generation,
            config: config.clone()
        });
    }
    Ok((config, token))
}

/// A token for the state of `inputs` (each path with the stamp recorded at
/// `loaded_at`), or `None` when a file's stamp changed since or the file
/// changed too shortly before `loaded_at` to be trusted. The database root
/// (a directory) is only part of the key.
fn inputs_token(
    inputs: &[(PathBuf, Option<FileStamp>)],
    loaded_at: std::time::SystemTime
) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    for (index, (path, recorded)) in inputs.iter().enumerate() {
        path.hash(&mut hasher);
        if index == DB_ROOT_INPUT {
            continue;
        }
        let current = FileStamp::of(path);
        if current != *recorded
            || current.is_some_and(|s| !s.settled_before(loaded_at))
        {
            return None;
        }
        current.hash(&mut hasher);
    }
    Some(hasher.finish())
}

/// Reads and merges the configuration files (see [`read_config`]), without
/// the run cache.
fn read_config_uncached() -> Result<Config> {
    let system_path = get_system_config_path();
    let system_val = read_config_value(&system_path)?;
    let user_path = get_user_config_path()?;
    let user_val = read_config_value(&user_path)?;
    let (project_val, project_cfg) = match get_project_config_path()? {
        Some(path) => read_project_config(&path),
        None => (Value::Mapping(Mapping::new()), Config::default())
    };

    let mut system_cfg = parse_config(&system_path, &system_val)?;
    let user_cfg = parse_config(&user_path, &user_val)?;

    let cache_path = get_remote_policy_cache_path();
    // Without the setting nothing would update it any more: whoever removes
    // that also lifts the policy.
    if system_cfg.remote_policy.is_some() && cache_path.exists() {
        let remote_policy: crate::types::Policy =
            serde_yaml::from_value(read_config_value(&cache_path)?)
                .with_context(|| {
                    format!(
                        "the remote policy in {} is not valid; delete it and \
                         run 'zoi sync' as root to fetch it again",
                        cache_path.display()
                    )
                })?;
        merge_policies(&mut system_cfg.policy, &remote_policy);
    }

    let system_policy = system_cfg.policy.clone();
    let mut merged_cfg = Config {
        policy: system_policy.clone(),
        ..Default::default()
    };

    merged_cfg.repos = system_cfg.repos;
    if !system_policy.repos_unoverridable {
        merged_cfg.repos.extend(user_cfg.repos);
        merged_cfg.repos.extend(project_cfg.repos);
    }
    merged_cfg.repos.sort();
    merged_cfg.repos.dedup();

    merged_cfg.added_registries = system_cfg.added_registries;
    if !system_policy.added_registries_unoverridable {
        merged_cfg
            .added_registries
            .extend(user_cfg.added_registries);
    }
    let mut seen_registries = HashSet::new();
    merged_cfg
        .added_registries
        .retain(|r| seen_registries.insert(r.url.clone()));

    merged_cfg.git_repos = system_cfg.git_repos;
    if !system_policy.git_repos_unoverridable {
        merged_cfg.git_repos.extend(user_cfg.git_repos);
        // A project's only join them: none takes a configured one's name.
        let taken: HashSet<String> = merged_cfg
            .git_repos
            .iter()
            .map(|url| git_repo_name(url).to_string())
            .collect();
        merged_cfg.git_repos.extend(
            project_cfg
                .git_repos
                .into_iter()
                .filter(|url| !taken.contains(git_repo_name(url)))
        );
    }
    merged_cfg.git_repos.sort();
    merged_cfg.git_repos.dedup();

    merged_cfg.package_managers = project_cfg
        .package_managers
        .or(user_cfg.package_managers)
        .or(system_cfg.package_managers);
    merged_cfg.native_package_manager = project_cfg
        .native_package_manager
        .or(user_cfg.native_package_manager)
        .or(system_cfg.native_package_manager);

    merged_cfg.remote_policy = system_cfg.remote_policy;

    if user_val.get("telemetry_enabled").is_some()
        && !system_policy.telemetry_enabled_unoverridable
    {
        merged_cfg.telemetry_enabled = user_cfg.telemetry_enabled;
    } else {
        merged_cfg.telemetry_enabled = system_cfg.telemetry_enabled;
    }
    // A project's configuration comes with its checkout, so it may only
    // turn telemetry off, never opt the user in.
    if project_val.get("telemetry_enabled").is_some()
        && !system_policy.telemetry_enabled_unoverridable
        && !project_cfg.telemetry_enabled
    {
        merged_cfg.telemetry_enabled = false;
    }

    if project_val.get("audit_log_enabled").is_some()
        && !system_policy.audit_log_enabled_unoverridable
    {
        merged_cfg.audit_log_enabled = project_cfg.audit_log_enabled;
    } else if user_val.get("audit_log_enabled").is_some()
        && !system_policy.audit_log_enabled_unoverridable
    {
        merged_cfg.audit_log_enabled = user_cfg.audit_log_enabled;
    } else {
        merged_cfg.audit_log_enabled = system_cfg.audit_log_enabled;
    }

    if project_val.get("rollback_enabled").is_some()
        && !system_policy.rollback_enabled_unoverridable
    {
        merged_cfg.rollback_enabled = project_cfg.rollback_enabled;
    } else if user_val.get("rollback_enabled").is_some()
        && !system_policy.rollback_enabled_unoverridable
    {
        merged_cfg.rollback_enabled = user_cfg.rollback_enabled;
    } else {
        merged_cfg.rollback_enabled = system_cfg.rollback_enabled;
    }

    if user_val.get("default_registry").is_some()
        && !system_policy.default_registry_unoverridable
    {
        merged_cfg.default_registry = user_cfg.default_registry;
    } else {
        merged_cfg.default_registry = system_cfg.default_registry;
    }

    if project_val.get("jobs").is_some() && !system_policy.jobs_unoverridable {
        merged_cfg.jobs = project_cfg.jobs;
    } else if user_val.get("jobs").is_some()
        && !system_policy.jobs_unoverridable
    {
        merged_cfg.jobs = user_cfg.jobs;
    } else {
        merged_cfg.jobs = system_cfg.jobs;
    }

    // Locked along with `jobs`: both say how much Zoi does at once.
    if project_val.get("download_jobs").is_some()
        && !system_policy.jobs_unoverridable
    {
        merged_cfg.download_jobs = project_cfg.download_jobs;
    } else if user_val.get("download_jobs").is_some()
        && !system_policy.jobs_unoverridable
    {
        merged_cfg.download_jobs = user_cfg.download_jobs;
    } else {
        merged_cfg.download_jobs = system_cfg.download_jobs;
    }

    // How much to do at once is about the machine that does it: a target
    // root (`zoi system distro build`, `--root`) that does not say follows
    // the host.
    if crate::sysroot::get_sysroot().is_some() {
        let (jobs, download_jobs) = host_job_settings();
        merged_cfg.jobs = merged_cfg.jobs.or(jobs);
        merged_cfg.download_jobs = merged_cfg.download_jobs.or(download_jobs);
    }

    if project_val.get("protect_db").is_some()
        && !system_policy.protect_db_unoverridable
    {
        merged_cfg.protect_db = project_cfg.protect_db;
    } else if user_val.get("protect_db").is_some()
        && !system_policy.protect_db_unoverridable
    {
        merged_cfg.protect_db = user_cfg.protect_db;
    } else {
        merged_cfg.protect_db = system_cfg.protect_db;
    }

    if project_val.get("max_resolution_depth").is_some()
        && !system_policy.max_resolution_depth_unoverridable
    {
        merged_cfg.max_resolution_depth = project_cfg.max_resolution_depth;
    } else if user_val.get("max_resolution_depth").is_some()
        && !system_policy.max_resolution_depth_unoverridable
    {
        merged_cfg.max_resolution_depth = user_cfg.max_resolution_depth;
    } else {
        merged_cfg.max_resolution_depth = system_cfg.max_resolution_depth;
    }

    if project_val.get("offline_mode").is_some()
        && !system_policy.offline_mode_unoverridable
    {
        merged_cfg.offline_mode = project_cfg.offline_mode;
    } else if user_val.get("offline_mode").is_some()
        && !system_policy.offline_mode_unoverridable
    {
        merged_cfg.offline_mode = user_cfg.offline_mode;
    } else {
        merged_cfg.offline_mode = system_cfg.offline_mode;
    }

    if project_val.get("strict_auto_deps").is_some() {
        merged_cfg.strict_auto_deps = project_cfg.strict_auto_deps;
    } else if user_val.get("strict_auto_deps").is_some() {
        merged_cfg.strict_auto_deps = user_cfg.strict_auto_deps;
    } else {
        merged_cfg.strict_auto_deps = system_cfg.strict_auto_deps;
    }

    if project_val.get("clean_requirements_on_remove").is_some() {
        merged_cfg.clean_requirements_on_remove =
            project_cfg.clean_requirements_on_remove;
    } else if user_val.get("clean_requirements_on_remove").is_some() {
        merged_cfg.clean_requirements_on_remove =
            user_cfg.clean_requirements_on_remove;
    } else {
        merged_cfg.clean_requirements_on_remove =
            system_cfg.clean_requirements_on_remove;
    }

    if user_val
        .get("policy")
        .and_then(|p| p.get("advisory_enforcement_unoverridable"))
        .is_some()
        && !system_policy.advisory_enforcement_unoverridable
    {
        merged_cfg.policy.advisory_enforcement_unoverridable =
            user_cfg.policy.advisory_enforcement_unoverridable;
    } else {
        merged_cfg.policy.advisory_enforcement_unoverridable =
            system_cfg.policy.advisory_enforcement_unoverridable;
    }

    merged_cfg.versions = system_cfg.versions;
    merged_cfg.versions.extend(user_cfg.versions);
    merged_cfg.versions.extend(project_cfg.versions);

    // A user can only protect more; the rest is for root to say. A checkout
    // has no say in what stays on the system.
    merged_cfg.unprotected_packages = system_cfg.unprotected_packages;
    merged_cfg.protected_packages = system_cfg.protected_packages;
    merged_cfg
        .protected_packages
        .extend(user_cfg.protected_packages);
    merged_cfg.protected_packages.sort();
    merged_cfg.protected_packages.dedup();

    merged_cfg.pkg_dirs = system_cfg.pkg_dirs;
    if !system_policy.pkg_dirs_unoverridable {
        merged_cfg.pkg_dirs.extend(user_cfg.pkg_dirs);
    }
    // In the order they are listed: the first one that has a file is used.
    let mut seen = HashSet::new();
    merged_cfg.pkg_dirs.retain(|dir| seen.insert(dir.clone()));

    merged_cfg.cache_mirrors = system_cfg.cache_mirrors;
    if !system_policy.cache_mirrors_unoverridable {
        merged_cfg.cache_mirrors.extend(user_cfg.cache_mirrors);
    }
    let mut seen = HashSet::new();
    merged_cfg
        .cache_mirrors
        .retain(|mirror| seen.insert(mirror.clone()));

    if !system_policy.allow_deny_lists_unoverridable {
        if user_cfg.policy.allowed_licenses.is_some() {
            merged_cfg.policy.allowed_licenses =
                user_cfg.policy.allowed_licenses;
        }
        if user_cfg.policy.denied_licenses.is_some() {
            merged_cfg.policy.denied_licenses = user_cfg.policy.denied_licenses;
        }
        if user_cfg.policy.allowed_packages.is_some() {
            merged_cfg.policy.allowed_packages =
                user_cfg.policy.allowed_packages;
        }
        if user_cfg.policy.denied_packages.is_some() {
            merged_cfg.policy.denied_packages = user_cfg.policy.denied_packages;
        }
        if user_cfg.policy.allowed_repos.is_some() {
            merged_cfg.policy.allowed_repos = user_cfg.policy.allowed_repos;
        }
        if user_cfg.policy.denied_repos.is_some() {
            merged_cfg.policy.denied_repos = user_cfg.policy.denied_repos;
        }
    }

    if !system_policy.signature_enforcement_unoverridable
        && user_cfg.policy.signature_enforcement.is_some()
    {
        merged_cfg.policy.signature_enforcement =
            user_cfg.policy.signature_enforcement;
    }

    if merged_cfg.default_registry.is_none() {
        // Derive the default registry from the single built-in `set` registry
        // (Zoidberg) when none has been configured by the user.
        let set_registry = crate::builtin::registry::get_set();
        let (handle, url, advisory_prefix, authorities) = match set_registry {
            Ok(Some(reg)) => {
                let builtin = get_builtin_authorities();
                (
                    reg.handle,
                    reg.git,
                    Some("ZSA".to_string()),
                    if builtin.is_empty() {
                        None
                    } else {
                        Some(builtin)
                    }
                )
            }
            // No set registry found, or the built-in definitions are
            // invalid. Fall back to the historical zoidberg defaults.
            Ok(None) | Err(_) => (
                "zoidberg".to_string(),
                get_default_registry(),
                Some("ZSA".to_string()),
                {
                    let b = get_builtin_authorities();
                    if b.is_empty() { None } else { Some(b) }
                }
            )
        };
        merged_cfg.default_registry = Some(Registry {
            handle,
            url,
            name: None,
            description: None,
            advisory_prefix,
            authorities,
            signing_keys: None
        });
    } else if let Some(ref mut reg) = merged_cfg.default_registry {
        apply_builtin_authorities(reg);
    }
    add_project_registries(&mut merged_cfg);
    for reg in &mut merged_cfg.added_registries {
        apply_builtin_authorities(reg);
    }
    for reg in merged_cfg
        .default_registry
        .iter_mut()
        .chain(&mut merged_cfg.added_registries)
    {
        apply_pinned_keys(reg);
    }

    if merged_cfg.package_managers.is_none()
        || merged_cfg.native_package_manager.is_none()
    {
        // What the last `zoi sync` detected, for display: it is kept apart
        // from the configuration, so a configured value is never replaced.
        let detected = read_detected_package_managers();
        if merged_cfg.package_managers.is_none() {
            merged_cfg.package_managers =
                detected.as_ref().map(|d| d.available.clone());
        }
        if merged_cfg.native_package_manager.is_none() {
            merged_cfg.native_package_manager = detected.and_then(|d| d.native);
        }
    }

    if merged_cfg.repos.is_empty()
        && let Some(reg) = &merged_cfg.default_registry
        && !reg.handle.is_empty()
    {
        let repo_path = lists_root(&reg.handle)?.join(&reg.handle);
        if repo_path.join("repo.yaml").exists()
            && let Ok(repo_config) = read_repo_config(&repo_path)
        {
            merged_cfg.repos = repo_config
                .repos
                .into_iter()
                .filter(|r| r.active)
                .map(|r| r.name)
                .collect();
        }
    }

    if project_val.get("system_generations_limit").is_some()
        && !system_policy.system_generations_limit_unoverridable
    {
        merged_cfg.system_generations_limit =
            project_cfg.system_generations_limit;
    } else if user_val.get("system_generations_limit").is_some()
        && !system_policy.system_generations_limit_unoverridable
    {
        merged_cfg.system_generations_limit = user_cfg.system_generations_limit;
    } else {
        merged_cfg.system_generations_limit =
            system_cfg.system_generations_limit;
    }

    if project_val.get("kernel_retention").is_some()
        && !system_policy.kernel_retention_unoverridable
    {
        merged_cfg.kernel_retention = project_cfg.kernel_retention;
    } else if user_val.get("kernel_retention").is_some()
        && !system_policy.kernel_retention_unoverridable
    {
        merged_cfg.kernel_retention = user_cfg.kernel_retention;
    } else if system_val.get("kernel_retention").is_some() {
        merged_cfg.kernel_retention = system_cfg.kernel_retention;
    }

    // Snapshots are of the whole system: only the system configuration
    // (`/etc/zoi/config.yaml`) decides when they are taken.
    if system_val.get("snapshots").is_some() {
        merged_cfg.snapshots = system_cfg.snapshots;
    }
    if system_val.get("snapshots_keep_important").is_some() {
        merged_cfg.snapshots_keep_important =
            system_cfg.snapshots_keep_important;
    }
    if system_val.get("snapshots_min_free").is_some() {
        merged_cfg.snapshots_min_free = system_cfg.snapshots_min_free;
    }

    if project_val.get("max_delta_steps").is_some()
        && !system_policy.max_delta_steps_unoverridable
    {
        merged_cfg.max_delta_steps = project_cfg.max_delta_steps;
    } else if user_val.get("max_delta_steps").is_some()
        && !system_policy.max_delta_steps_unoverridable
    {
        merged_cfg.max_delta_steps = user_cfg.max_delta_steps;
    } else {
        merged_cfg.max_delta_steps = system_cfg.max_delta_steps;
    }

    if project_val.get("clean_old_archives").is_some()
        && !system_policy.clean_old_archives_unoverridable
    {
        merged_cfg.clean_old_archives = project_cfg.clean_old_archives;
    } else if user_val.get("clean_old_archives").is_some()
        && !system_policy.clean_old_archives_unoverridable
    {
        merged_cfg.clean_old_archives = user_cfg.clean_old_archives;
    } else {
        merged_cfg.clean_old_archives = system_cfg.clean_old_archives;
    }

    Ok(merged_cfg)
}

/// Writes what `config` changes about the user's configuration file.
///
/// Settings that are as the file has them are not written: one the user
/// never set would otherwise appear with its default value and override the
/// system's. Settings this Zoi does not know stay. To write a value that is
/// the default, use [`crate::config_settings::change`].
///
/// # Errors
///
/// Returns an error if the file there is not valid, the configuration
/// directory cannot be created or the file cannot be written.
pub fn write_user_config(config: &Config) -> Result<()> {
    /// `config`'s settings, by key.
    fn settings(config: &Config) -> Result<Mapping> {
        match without_nulls(serde_yaml::to_value(config)?) {
            Value::Mapping(map) => Ok(map),
            _ => Err(anyhow!("the configuration is not a list of settings"))
        }
    }
    let path = get_user_config_path()?;
    let before = settings(&read_config_from_path(&path)?)?;
    let after = settings(config)?;
    let mut map = crate::config_settings::read(&path)?;
    let mut changed = false;
    let nothing = Value::Null;
    let removed = before
        .keys()
        .filter(|key| !after.contains_key(*key))
        .map(|key| (key, &nothing));
    for (key, value) in after.iter().chain(removed) {
        if before.get(key) == Some(value) {
            continue;
        }
        changed = true;
        let empty = match value {
            Value::Null => true,
            Value::Sequence(items) => items.is_empty(),
            Value::Mapping(items) => items.is_empty(),
            _ => false
        };
        if empty {
            map.remove(key);
        } else {
            map.insert(key.clone(), value.clone());
        }
    }
    if changed {
        crate::config_settings::write(&path, map)?;
    }
    Ok(())
}

/// Verifies a remote file against a set of trusted PGP keys.
///
/// # Errors
///
/// Returns an error if:
/// - The file or its signature cannot be fetched.
/// - The signature is invalid or not signed by a trusted key.
pub fn verify_remote_file(
    url: &str,
    trusted_keys: &[String]
) -> Result<Vec<u8>> {
    let client = crate::utils::get_http_client()?;

    let response = client.get(url).send()?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to fetch remote file '{url}': {}",
            response.status()
        ));
    }
    let data = response.bytes()?;

    let sig_url = format!("{url}.sig");
    let sig_response = client.get(&sig_url).send()?;
    if !sig_response.status().is_success() {
        return Err(anyhow!(
            "Failed to fetch signature for '{url}': {}",
            sig_response.status()
        ));
    }
    let sig = sig_response.bytes()?;

    let trusted_certs =
        crate::pgp::get_certs_by_name_or_fingerprint(trusted_keys)?;

    let temp_dir = tempfile::Builder::new().prefix("zoi-verify-").tempdir()?;
    let data_path = temp_dir.path().join("data");
    let sig_path = temp_dir.path().join("sig");

    fs::write(&data_path, &data)?;
    fs::write(&sig_path, &sig)?;

    crate::pgp::verify_detached_signature_multi_key(
        &data_path,
        &sig_path,
        trusted_certs
    )?;

    Ok(data.to_vec())
}

/// Adds a repository to the user-specific configuration.
///
/// # Errors
///
/// Returns an error if the repository already exists or if the configuration
/// cannot be written.
pub fn add_repo(repo_name: &str) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;
    seed_user_repos(&mut config)?;
    let lower_repo_name = repo_name.to_lowercase();
    if config.repos.contains(&lower_repo_name) {
        return Err(anyhow!(
            "Repository '{repo_name}' already exists in user config."
        ));
    }
    config.repos.push(lower_repo_name);
    write_user_config(&config)
}

/// The `repos` list of the user configuration as written (empty when it
/// lists none, which means the registry's defaults).
///
/// # Errors
///
/// Returns an error if the user configuration cannot be read.
pub fn read_user_repos() -> Result<Vec<String>> {
    Ok(read_config_from_path(&get_user_config_path()?)?.repos)
}

/// Replaces the `repos` list of the user configuration with `repos`
/// exactly (an empty list stands for the registry's defaults again).
///
/// # Errors
///
/// Returns an error if the user configuration cannot be read or written.
pub fn write_user_repos(repos: Vec<String>) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;
    config.repos = repos;
    write_user_config(&config)
}

/// Fills an empty user `repos` list with the repositories active now.
///
/// While no configuration lists repositories, the default registry's
/// `repo.yaml` decides which are active. Writing a list of one repository
/// would replace all of those, so the first `zoi repo add` or `zoi repo rm`
/// starts from what is active instead.
///
/// # Errors
///
/// Returns an error if the merged configuration cannot be read.
fn seed_user_repos(user: &mut Config) -> Result<()> {
    if user.repos.is_empty() {
        user.repos = read_config()?.repos;
    }
    Ok(())
}

/// The repositories that the system or project configuration enables: they
/// stay active whatever the user's list says.
#[must_use]
pub fn fixed_repos() -> Vec<String> {
    let system =
        read_config_from_path(&get_system_config_path()).unwrap_or_default();
    let project = get_project_config_path()
        .ok()
        .flatten()
        .and_then(|path| read_config_from_path(&path).ok())
        .unwrap_or_default();
    system.repos.into_iter().chain(project.repos).collect()
}

/// Removes a repository from the user-specific configuration.
///
/// # Errors
///
/// Returns an error if the repository is not found or if the configuration
/// cannot be written.
pub fn remove_repo(repo_name: &str) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;
    seed_user_repos(&mut config)?;
    let lower_repo_name = repo_name.to_lowercase();
    if let Some(pos) = config.repos.iter().position(|r| r == &lower_repo_name) {
        if fixed_repos().contains(&lower_repo_name) {
            return Err(anyhow!(
                "Repository '{repo_name}' is enabled by the system or project \
                 configuration and cannot be removed from the user config."
            ));
        }
        config.repos.remove(pos);
        if config.repos.is_empty() {
            return Err(anyhow!(
                "Cannot remove '{repo_name}': it is the last active \
                 repository, and an empty list means the registry's defaults."
            ));
        }
        write_user_config(&config)
    } else {
        Err(anyhow!(
            "Repository '{repo_name}' not found in user config."
        ))
    }
}

/// Prompts the user to interactively add a repository.
///
/// # Errors
///
/// Returns an error if:
/// - Input/output operations fail.
/// - The user provides invalid input.
/// - The repository cannot be added.
pub fn interactive_add_repo() -> Result<()> {
    let config = read_config()?;
    let all_repos = get_all_repos()?;

    let available_repos: Vec<_> = all_repos
        .into_iter()
        .filter(|r| !config.repos.contains(&r.to_lowercase()))
        .collect();

    if available_repos.is_empty() {
        println!("{}", "No new repositories available to add.".yellow());
        return Ok(());
    }

    println!("{}", "Available repositories to add:".green());
    for (i, repo) in available_repos.iter().enumerate() {
        println!("[{}] {}", i + 1, repo);
    }

    print!(
        "\n{}",
        "Select a repository to add (or 'q' to quit): ".yellow()
    );
    let _ = io::stdout().flush();

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let input = input.trim();

    if input == "q" {
        println!("Aborted.");
        return Ok(());
    }

    let choice: usize = match input.parse() {
        Ok(num) => num,
        Err(_) => return Err(anyhow!("Invalid input."))
    };

    if choice > 0 && choice <= available_repos.len() {
        let repo_to_add = available_repos
            .get(choice - 1)
            .ok_or_else(|| anyhow!("Invalid choice"))?;
        add_repo(repo_to_add)?;
        println!("Repository '{}' added successfully.", repo_to_add.green());
    } else {
        return Err(anyhow!("Invalid selection."));
    }

    Ok(())
}

/// Returns a list of all available repositories from the default registry.
///
/// # Errors
///
/// Returns an error if the repository configuration cannot be read.
pub fn get_all_repos() -> Result<Vec<String>> {
    let config = read_config()?;

    if let Some(default_reg) = config.default_registry
        && !default_reg.handle.is_empty()
    {
        let default_reg_path =
            lists_root(&default_reg.handle)?.join(default_reg.handle);
        if default_reg_path.join("repo.yaml").exists() {
            let repo_config = read_repo_config(&default_reg_path)?;
            return Ok(repo_config.repos.into_iter().map(|r| r.name).collect());
        }
    }

    Ok(Vec::new())
}

/// Clones a git repository into the local git root.
///
/// # Errors
///
/// Returns an error if:
/// - The target directory already exists.
/// - The `git clone` command fails.
/// - The user configuration cannot be updated.
pub fn clone_git_repo(url: &str) -> Result<()> {
    // A URL starting with `-` would be parsed by git as an option (e.g.
    // `--upload-pack=...`), so it is rejected and `--` ends option parsing.
    if url.starts_with('-') {
        return Err(anyhow!(
            "Refusing to clone '{url}': a git URL must not start with '-'."
        ));
    }
    let git_root = get_git_root()?;
    fs::create_dir_all(&git_root)?;
    let repo_name = url
        .trim_end_matches('/')
        .split('/')
        .next_back()
        .unwrap_or("repo")
        .trim_end_matches(".git");
    let target = git_root.join(repo_name);
    if target.exists() {
        return Err(anyhow!(
            "Git repo '{repo_name}' already exists at {}",
            target.display()
        ));
    }
    println!("Cloning '{}' into {}...", url.cyan(), target.display());
    let status = crate::git::command()
        .arg("clone")
        .arg("--depth=1")
        .arg("--")
        .arg(url)
        .arg(&target)
        .status()?;
    if !status.success() {
        return Err(anyhow!("git clone failed"));
    }

    let mut config = read_config_from_path(&get_user_config_path()?)?;
    if !config.git_repos.iter().any(|repo_url| repo_url == url) {
        config.git_repos.push(url.to_string());
        write_user_config(&config)?;
    }

    println!(
        "Cloned git repo as '{}' (use with '#git@{}/<pkg>')",
        repo_name.green(),
        repo_name
    );
    Ok(())
}

/// Lists all cloned git repositories.
///
/// # Errors
///
/// Returns an error if the git root directory cannot be read.
pub fn list_git_repos() -> Result<Vec<String>> {
    let git_root = get_git_root()?;
    if !git_root.exists() {
        return Ok(Vec::new());
    }

    let mut repos = Vec::new();
    for entry in fs::read_dir(git_root)? {
        let entry = entry?;
        if entry.path().is_dir() {
            repos.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    repos.sort();
    Ok(repos)
}

/// Removes a cloned git repository.
///
/// # Errors
///
/// Returns an error if the repository is not found or cannot be removed.
pub fn remove_git_repo(repo_name: &str) -> Result<()> {
    crate::utils::validate_path_component(repo_name)?;
    let git_root = get_git_root()?;
    let target = git_root.join(repo_name);
    if !target.exists() {
        return Err(anyhow!("Git repository '{repo_name}' not found."));
    }

    let mut config = read_config_from_path(&get_user_config_path()?)?;
    let mut removed = false;
    config.git_repos.retain(|url| {
        let name_from_url = url
            .trim_end_matches('/')
            .split('/')
            .next_back()
            .unwrap_or_default()
            .trim_end_matches(".git");
        if name_from_url == repo_name {
            removed = true;
            false
        } else {
            true
        }
    });

    if removed {
        write_user_config(&config)?;
    }

    fs::remove_dir_all(&target)?;
    println!(
        "Removed git repository '{}' from {}",
        repo_name.green(),
        target.display()
    );
    Ok(())
}

/// Adds a cache mirror URL to the user-specific configuration.
///
/// # Errors
///
/// Returns an error if the mirror already exists or the configuration cannot be
/// written.
pub fn add_cache_mirror(url: &str) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;
    if config.cache_mirrors.iter().any(|existing| existing == url) {
        return Err(anyhow!("Cache mirror '{url}' already exists."));
    }
    config.cache_mirrors.push(url.to_string());
    write_user_config(&config)
}

/// Removes a cache mirror URL from the user-specific configuration.
///
/// # Errors
///
/// Returns an error if the mirror is not found or the configuration cannot be
/// written.
pub fn remove_cache_mirror(url: &str) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;
    if let Some(pos) = config
        .cache_mirrors
        .iter()
        .position(|existing| existing == url)
    {
        config.cache_mirrors.remove(pos);
        write_user_config(&config)
    } else {
        Err(anyhow!("Cache mirror '{url}' not found."))
    }
}

/// Returns the built-in trust authorities for a built-in registry.
///
/// Only the official `set` registry carries Zoi's built-in Root-of-Trust
/// authorities (the PGP keys embedded at build time). Third-party and other
/// built-in registries have no authorities and return `None` so their state is
/// not implicitly trusted.
fn authorities_for_builtin(
    builtin: &crate::types::BuiltinRegistry
) -> Option<Vec<String>> {
    if !builtin.set {
        return None;
    }
    let authorities = get_builtin_authorities();
    if authorities.is_empty() {
        None
    } else {
        Some(authorities)
    }
}

/// Sets the default registry in the user-specific configuration.
///
/// Accepts either a built-in registry handle (e.g. `zoidberg`) or a URL. When
/// a handle matching a built-in registry is given, its metadata is used to
/// populate the registry entry. This effectively marks that registry as the
/// single "set" (default) registry for Zoi, so setting a new registry clears
/// any previously set default.
///
/// # Errors
///
/// Returns an error if the configuration cannot be written.
pub fn set_default_registry(url_or_handle: &str) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;

    let registry =
        if let Some(builtin) = crate::builtin::registry::get(url_or_handle) {
            let authorities = authorities_for_builtin(&builtin);
            Registry {
                handle: builtin.handle.clone(),
                url: builtin.git,
                name: Some(builtin.name),
                description: Some(builtin.description),
                advisory_prefix: None,
                authorities,
                signing_keys: None
            }
        } else {
            Registry {
                handle: String::new(),
                url: url_or_handle.to_string(),
                name: None,
                description: None,
                advisory_prefix: None,
                authorities: None,
                signing_keys: None
            }
        };

    config.default_registry = Some(registry);
    write_user_config(&config)
}

/// Sets the default registry in the user-specific configuration.
///
/// # Errors
///
/// Returns an error if the configuration cannot be written.
pub fn set_user_default_registry(
    default_registry: Option<Registry>
) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;
    config.default_registry = default_registry;
    write_user_config(&config)
}

/// Adds a registry to the list of added registries in the user-specific
/// configuration.
///
/// Accepts either a built-in registry handle (e.g. `docker`) or a URL. When a
/// handle matching a built-in registry is given, its metadata is used to
/// populate the registry entry.
///
/// # Errors
///
/// Returns an error if the registry already exists, or if the configuration
/// cannot be written.
pub fn add_added_registry(url_or_handle: &str) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;

    let (handle, url, name, description, authorities) =
        if let Some(builtin) = crate::builtin::registry::get(url_or_handle) {
            let authorities = authorities_for_builtin(&builtin);
            (
                Some(builtin.handle),
                builtin.git,
                Some(builtin.name),
                Some(builtin.description),
                authorities
            )
        } else {
            (None, url_or_handle.to_string(), None, None, None)
        };

    push_added_registry(
        &mut config,
        Registry {
            handle: handle.unwrap_or_default(),
            url,
            name,
            description,
            advisory_prefix: None,
            authorities,
            signing_keys: None
        },
        url_or_handle
    )?;

    write_user_config(&config)
}

/// Adds a fully resolved registry to the configuration.
///
/// Unlike [`add_added_registry`], which can only fill in metadata for built-in
/// registries, this accepts a registry whose `repo.yaml` has already been
/// fetched and parsed, so a registry added by URL immediately records its real
/// handle, name, description and advisory prefix.
///
/// # Errors
///
/// Returns an error if the registry already exists, its handle is empty, or
/// the configuration cannot be written.
pub fn add_resolved_registry(registry: Registry) -> Result<()> {
    if registry.handle.is_empty() {
        return Err(anyhow!(
            "Cannot add registry from '{}': it declares no 'name' to use as a \
             handle.",
            registry.url
        ));
    }

    let mut config = read_config_from_path(&get_user_config_path()?)?;
    let identity = registry.url.clone();
    push_added_registry(&mut config, registry, &identity)?;

    write_user_config(&config)
}

/// What is appended to a registry's handle for the file with its pinned
/// keys ([`write_pinned_keys`]).
const PINNED_KEYS_SUFFIX: &str = ".keys.yaml";

/// The signing keys a sync pinned for a registry the user's configuration
/// does not have.
#[derive(serde::Serialize, serde::Deserialize)]
struct PinnedKeys {
    /// The registry they are for.
    url: String,
    /// Their fingerprints.
    signing_keys: Vec<String>
}

/// Remembers `registry`'s signing keys next to its copy in `db_root`, for a
/// registry the user's configuration does not have (the system's has it):
/// [`read_config`] gives them back to it. Does nothing when it has none.
///
/// # Errors
///
/// Returns an error if its handle is not a safe file name or the file cannot
/// be written.
pub fn write_pinned_keys(db_root: &Path, registry: &Registry) -> Result<()> {
    let Some(signing_keys) = registry.signing_keys.clone() else {
        return Ok(());
    };
    crate::utils::validate_registry_handle(&registry.handle)?;
    let pinned = PinnedKeys {
        url: registry.url.clone(),
        signing_keys
    };
    // Whole or not at all: a damaged file would pin nothing.
    crate::atomic::write(
        &db_root.join(format!("{}{PINNED_KEYS_SUFFIX}", registry.handle)),
        serde_yaml::to_string(&pinned)?,
        0o644
    )
}

/// Gives `registry` the keys an earlier sync pinned for it
/// ([`write_pinned_keys`]) when the configuration names no keys for it. They
/// are looked for where a global sync writes, never in a project's database.
fn apply_pinned_keys(registry: &mut Registry) {
    if registry.authorities.is_some()
        || registry.signing_keys.is_some()
        || crate::utils::validate_registry_handle(&registry.handle).is_err()
    {
        return;
    }
    let system = crate::utils::get_db_base_dir(crate::types::Scope::System);
    let roots = [get_db_root().ok(), system.ok()];
    registry.signing_keys = roots.iter().flatten().find_map(|root| {
        let path =
            root.join(format!("{}{PINNED_KEYS_SUFFIX}", registry.handle));
        let pinned: PinnedKeys =
            serde_yaml::from_str(&fs::read_to_string(path).ok()?).ok()?;
        same_git_url(&pinned.url, &registry.url).then_some(pinned.signing_keys)
    });
}

/// Validates a registry and appends it to `config`, rejecting duplicates.
///
/// A registry is a duplicate if either its URL or its handle is already
/// registered, so a registry cannot be added twice under two spellings of the
/// same identity.
///
/// # Errors
///
/// Returns an error if the registry handle is not a safe path component or
/// the registry is already present.
fn push_added_registry(
    config: &mut Config,
    registry: Registry,
    identity: &str
) -> Result<()> {
    // Handles become directory names under the database root, so reject
    // anything that could escape it. An empty handle is filled in on sync.
    if !registry.handle.is_empty() {
        crate::utils::validate_registry_handle(&registry.handle)?;
    }

    // Two registries with one handle would be synced into one directory.
    if !registry.handle.is_empty()
        && let Some(default) = read_config()
            .ok()
            .and_then(|merged| merged.default_registry)
        && default.handle.eq_ignore_ascii_case(&registry.handle)
        && !same_git_url(&default.url, &registry.url)
    {
        return Err(anyhow!(
            "The default registry ({}) is already called '{}'.",
            default.url,
            default.handle
        ));
    }

    if config
        .added_registries
        .iter()
        .any(|r| r.url == registry.url)
        || (!registry.handle.is_empty()
            && config
                .added_registries
                .iter()
                .any(|r| r.handle == registry.handle))
    {
        return Err(anyhow!(
            "Registry with URL or handle '{identity}' already exists."
        ));
    }

    config.added_registries.push(registry);
    Ok(())
}

/// Removes an added registry by its handle or URL.
///
/// # Errors
///
/// Returns an error if the registry is not found or the configuration cannot be
/// updated.
pub fn remove_added_registry(handle_or_url: &str) -> Result<()> {
    let mut config = read_config_from_path(&get_user_config_path()?)?;
    if let Some(pos) = config
        .added_registries
        .iter()
        .position(|r| r.handle == handle_or_url || r.url == handle_or_url)
    {
        let removed_registry = config.added_registries.remove(pos);
        if !removed_registry.handle.is_empty() {
            let db_root = get_db_root()?;
            let repo_path = db_root.join(&removed_registry.handle);
            if repo_path.exists() {
                fs::remove_dir_all(repo_path)?;
            }
            // Its package index (`<handle>.db`, with SQLite's journal
            // files) goes with it.
            if crate::utils::validate_registry_handle(&removed_registry.handle)
                .is_ok()
            {
                for suffix in [
                    ".db",
                    ".db-wal",
                    ".db-shm",
                    ".db-journal",
                    PINNED_KEYS_SUFFIX
                ] {
                    let _ =
                        fs::remove_file(db_root.join(format!(
                            "{}{suffix}",
                            removed_registry.handle
                        )));
                }
            }
        }
        write_user_config(&config)
    } else {
        Err(anyhow!(
            "Added registry with handle or URL '{handle_or_url}' not found."
        ))
    }
}

/// Reads the repository configuration from the specified database path.
///
/// # Errors
///
/// Returns an error if `repo.yaml` is not found or cannot be parsed.
///
/// The parsed file is reused for the run while it is unchanged (see
/// [`FileCache`]): resolution reads it for every package it looks up.
pub fn read_repo_config(db_path: &Path) -> Result<RepoConfig> {
    /// Parsed `repo.yaml` files, by path.
    static REPO_CONFIGS: FileCache<RepoConfig> = FileCache::new();
    REPO_CONFIGS.get_or_load(&db_path.join("repo.yaml"), || {
        let config_path =
            crate::utils::safe_join(db_path, Path::new("repo.yaml"))?;
        if !config_path.exists() {
            return Err(anyhow!(
                "repo.yaml not found in the root of the package database."
            ));
        }
        let content = fs::read_to_string(&config_path)?;
        let config: RepoConfig = serde_yaml::from_str(&content)?;
        Ok(config)
    })
}

/// Reads the user-specific configuration.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read or parsed.
pub fn read_user_config() -> Result<Config> {
    read_config_from_path(&get_user_config_path()?)
}

/// The registries the system or the user configured, without those a project
/// adds ([`set_project_registries`]).
///
/// # Errors
///
/// Returns an error if the configuration cannot be read or parsed.
pub fn configured_registries() -> Result<Vec<Registry>> {
    let mut registries =
        read_config_from_path(&get_system_config_path())?.added_registries;
    registries.extend(read_user_config()?.added_registries);
    registries.extend(read_config()?.default_registry);
    Ok(registries)
}

/// Updates the global package versions in the user-specific configuration.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read or written.
pub fn update_global_versions<S: ::std::hash::BuildHasher>(
    versions: HashMap<String, String, S>
) -> Result<()> {
    let mut config = read_user_config()?;
    config.versions.extend(versions);
    write_user_config(&config)
}

/// Synchronizes the remote security policy if configured in system
/// `config.yaml`.
///
/// This allows organizations to manage security constraints (allowed/denied
/// lists) centrally. It verifies the policy's PGP signature before caching it
/// locally.
///
/// # Errors
///
/// Returns an error if:
/// - The configuration cannot be read.
/// - The remote policy or its signature cannot be downloaded and no copy of it
///   was verified before. With such a copy, which stays in force, that is only
///   a warning.
/// - The signature verification fails, or the policy is not valid.
pub fn sync_remote_policy() -> Result<()> {
    /// Fetches `url`.
    fn fetch(url: &str) -> Result<Vec<u8>> {
        let client = crate::utils::get_http_client()?;
        let response = client.get(url).send()?.error_for_status()?;
        Ok(response.bytes()?.to_vec())
    }

    let config = read_config()?;
    let Some(remote_cfg) = &config.remote_policy else {
        return Ok(());
    };

    println!("{} Syncing remote security policy...", "::".bold().blue());

    let cache_path = get_remote_policy_cache_path();
    let fetched = if crate::offline::is_offline() {
        Err(anyhow!("Zoi is in offline mode"))
    } else {
        fetch(&remote_cfg.url)
            .and_then(|policy| Ok((policy, fetch(&remote_cfg.signature_url)?)))
    };
    let (policy_content, sig_content) = match fetched {
        Ok(fetched) => fetched,
        Err(e) if cache_path.exists() => {
            eprintln!(
                "{} could not fetch the remote policy, so the one fetched \
                 before stays in force: {e:#}",
                "Warning:".yellow()
            );
            return Ok(());
        }
        Err(e) => {
            return Err(e.context("could not fetch the remote policy"));
        }
    };

    let trusted_certs =
        crate::pgp::get_certs_by_name_or_fingerprint(&remote_cfg.trusted_keys)?;

    let temp_dir = tempfile::Builder::new().prefix("zoi-policy-").tempdir()?;
    let temp_policy_path = temp_dir.path().join("policy.yaml");
    let temp_sig_path = temp_dir.path().join("policy.yaml.sig");

    fs::write(&temp_policy_path, &policy_content)?;
    fs::write(&temp_sig_path, &sig_content)?;

    crate::pgp::verify_detached_signature_multi_key(
        &temp_policy_path,
        &temp_sig_path,
        trusted_certs
    )
    .context("the remote policy's signature could not be verified")?;
    // Zoi refuses to run with a policy it cannot read, so such a one must
    // not replace the one in force.
    parse_policy(&policy_content).context("the remote policy is not valid")?;

    if fs::read(&cache_path).is_ok_and(|old| old == policy_content) {
        println!("{}", "Remote policy is up to date.".green());
        return Ok(());
    }
    if let Err(e) = crate::atomic::write(&cache_path, &policy_content, 0o644) {
        // Everyone can sync, but the policy is the whole system's.
        let not_allowed = e.chain().any(|cause| {
            cause
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
        });
        if not_allowed {
            eprintln!(
                "{} the remote policy has changed, but only root can store \
                 it: run 'sudo zoi sync'.",
                "Warning:".yellow()
            );
            return Ok(());
        }
        return Err(e);
    }
    crate::utils::invalidate_run_caches();

    println!(
        "{}",
        "Remote policy verified and cached successfully.".green()
    );
    Ok(())
}

/// Reads a remote policy file's content.
fn parse_policy(content: &[u8]) -> Result<crate::types::Policy> {
    match without_nulls(serde_yaml::from_slice(content)?) {
        Value::Null => Ok(crate::types::Policy::default()),
        value => Ok(serde_yaml::from_value(value)?)
    }
}

/// Merges a remote security policy into the local machine policy.
///
/// Precedence: If a field is already unoverridable in the base (machine)
/// policy, it remains so. Otherwise, the remote policy's unoverridable flags
/// and lists are added/merged into the local state.
fn merge_policies(
    base: &mut crate::types::Policy,
    remote: &crate::types::Policy
) {
    if remote.repos_unoverridable {
        base.repos_unoverridable = true;
    }
    if remote.telemetry_enabled_unoverridable {
        base.telemetry_enabled_unoverridable = true;
    }
    if remote.audit_log_enabled_unoverridable {
        base.audit_log_enabled_unoverridable = true;
    }
    if remote.rollback_enabled_unoverridable {
        base.rollback_enabled_unoverridable = true;
    }
    if remote.default_registry_unoverridable {
        base.default_registry_unoverridable = true;
    }
    if remote.added_registries_unoverridable {
        base.added_registries_unoverridable = true;
    }
    if remote.git_repos_unoverridable {
        base.git_repos_unoverridable = true;
    }
    if remote.allow_deny_lists_unoverridable {
        base.allow_deny_lists_unoverridable = true;
    }
    if remote.signature_enforcement_unoverridable {
        base.signature_enforcement_unoverridable = true;
    }
    if remote.protected_packages_unoverridable {
        base.protected_packages_unoverridable = true;
    }
    if remote.protect_db_unoverridable {
        base.protect_db_unoverridable = true;
    }
    if remote.max_resolution_depth_unoverridable {
        base.max_resolution_depth_unoverridable = true;
    }
    if remote.offline_mode_unoverridable {
        base.offline_mode_unoverridable = true;
    }
    if remote.pkg_dirs_unoverridable {
        base.pkg_dirs_unoverridable = true;
    }
    if remote.cache_mirrors_unoverridable {
        base.cache_mirrors_unoverridable = true;
    }
    if remote.jobs_unoverridable {
        base.jobs_unoverridable = true;
    }
    if remote.advisory_enforcement_unoverridable {
        base.advisory_enforcement_unoverridable = true;
    }
    if remote.max_delta_steps_unoverridable {
        base.max_delta_steps_unoverridable = true;
    }
    if remote.clean_old_archives_unoverridable {
        base.clean_old_archives_unoverridable = true;
    }
    if remote.kernel_retention_unoverridable {
        base.kernel_retention_unoverridable = true;
    }
    if remote.system_generations_limit_unoverridable {
        base.system_generations_limit_unoverridable = true;
    }

    if let Some(allowed) = &remote.allowed_licenses {
        base.allowed_licenses
            .get_or_insert_with(Vec::new)
            .extend(allowed.clone());
    }
    if let Some(denied) = &remote.denied_licenses {
        base.denied_licenses
            .get_or_insert_with(Vec::new)
            .extend(denied.clone());
    }
    if let Some(allowed) = &remote.allowed_packages {
        base.allowed_packages
            .get_or_insert_with(Vec::new)
            .extend(allowed.clone());
    }
    if let Some(denied) = &remote.denied_packages {
        base.denied_packages
            .get_or_insert_with(Vec::new)
            .extend(denied.clone());
    }
    if let Some(allowed) = &remote.allowed_repos {
        base.allowed_repos
            .get_or_insert_with(Vec::new)
            .extend(allowed.clone());
    }
    if let Some(denied) = &remote.denied_repos {
        base.denied_repos
            .get_or_insert_with(Vec::new)
            .extend(denied.clone());
    }

    if let Some(remote_sig) = &remote.signature_enforcement {
        if let Some(ref mut base_sig) = base.signature_enforcement {
            if remote_sig.enable {
                base_sig.enable = true;
            }
            if remote_sig.require_post_quantum {
                base_sig.require_post_quantum = true;
            }
            base_sig
                .trusted_keys
                .extend(remote_sig.trusted_keys.clone());
            base_sig.trusted_keys.sort();
            base_sig.trusted_keys.dedup();
        } else {
            base.signature_enforcement = Some(remote_sig.clone());
        }
    }
}
