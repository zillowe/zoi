use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use zoi_core::types::Scope;

/// Project-local configuration overrides.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ProjectLocalConfig {
    /// Whether the project's packages are installed into the project
    /// (`./.zoi/pkgs`, the default) rather than the user's scope.
    #[serde(default = "default_local")]
    pub local: bool
}

impl Default for ProjectLocalConfig {
    fn default() -> Self {
        Self {
            local: default_local()
        }
    }
}

/// The default of `project.config.local`: project packages stay in the
/// project.
fn default_local() -> bool {
    true
}

/// Shell configuration for the project.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ShellSpec {
    /// Environment variables for the shell, potentially platform-specific.
    #[serde(default)]
    pub env: PlatformOrEnvMap
}

/// Specification for a project-scoped registry.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RegistrySpec {
    /// The URL of the registry.
    pub url: String,
    /// The git revision of the registry.
    #[serde(default)]
    pub revision: Option<String>,
    /// How the project uses the registry: `"added"` (the default) makes it
    /// available as `#handle@repo/name`, `"set"` makes it the project's
    /// default registry, which bare package names resolve from.
    #[serde(rename = "type", default)]
    pub registry_type: Option<String>
}

/// Specification for a repository import.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ImportSpec {
    /// The repository in `owner/repo` form.
    pub repo: String,
    /// The git revision to import.
    #[serde(default)]
    pub rev: Option<String>
}

/// Specification for exported package definitions.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct PackageExportSpec {
    /// The main package definition.
    #[serde(default)]
    pub main: Option<String>,
    /// Named additional package definitions.
    #[serde(default)]
    pub packages: BTreeMap<String, String>
}

/// Specification for a package dependency.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct PackageSpec {
    /// The build type to use when the package is built from source (as
    /// `zoi install --type`).
    #[serde(rename = "type")]
    pub package_type: Option<String>,
    /// How the package is installed: `"source"` always builds it,
    /// `"pre-compiled"` (the default) uses a published archive when there is
    /// one.
    pub install_method: Option<String>,
    /// List of sub-packages to install.
    pub sub_packages: Option<Vec<String>>,
    /// The version requirement for the package.
    pub version: Option<String>,
    /// Dependencies specific to this package.
    pub dependencies: Option<zoi_core::types::Dependencies>,
    /// List of build/install options.
    pub options: Option<Vec<String>>,
    /// List of optional features to enable.
    pub optionals: Option<Vec<String>>
}

/// Represents the evaluation of a project's `zoi.lua` configuration.
///
/// This struct acts as the central definition for a project environment. It
/// unifies the scriptable package and registry requirements, task aliases
/// (`tasks`), environment setups (`environments`), ephemeral shell
/// configuration (`shell`), and declarative package checks (`checks`)
/// defined in `zoi.lua`.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[allow(dead_code)]
pub struct ProjectConfig {
    /// The name of the project.
    pub name: String,
    /// Registries scoped specifically to this project.
    #[serde(default)]
    pub registries: HashMap<String, RegistrySpec>,
    /// Declarative package checks (legacy v1).
    #[serde(default)]
    pub packages: Vec<PackageCheck>,
    /// A flat list of simple package dependencies. Each entry may be a plain
    /// package name (e.g. `eza`) or a version requirement expressed as a map
    /// (e.g. `fzf: "0.44.1"`, which is normalized to `fzf@0.44.1`).
    #[serde(default, deserialize_with = "deserialize_pkgs")]
    pub pkgs: Vec<String>,
    /// A map of packages defining explicit version requirements and options.
    #[serde(default)]
    pub pkgs_v2: HashMap<String, PackageSpec>,
    /// Project-local configuration overrides (e.g. `--local` isolation).
    #[serde(default)]
    pub config: ProjectLocalConfig,
    /// Declared task aliases and their underlying scripts.
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
    /// Full environment setup groups.
    #[serde(default)]
    pub environments: Vec<EnvironmentSpec>,
    /// Ephemeral shell configurations.
    #[serde(default)]
    pub shell: Option<ShellSpec>,
    /// Repository imports declared by the configuration.
    #[serde(default)]
    pub imports: BTreeMap<String, ImportSpec>,
    /// Package definitions exported by a repository configuration.
    #[serde(default)]
    pub package_export: Option<PackageExportSpec>
}

/// Deserializes the flat `pkgs` list where each entry can either be a plain
/// package name or a map of `name -> version` (e.g. `fzf: "0.44.1"`). Versioned
/// entries are normalized to the canonical `name@version` form.
fn deserialize_pkgs<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>
{
    let entries = Vec::<serde_json::Value>::deserialize(deserializer)
        .map_err(serde::de::Error::custom)?;

    let mut pkgs = Vec::new();
    for entry in entries {
        match entry {
            serde_json::Value::String(name) => pkgs.push(name),
            serde_json::Value::Object(map) => {
                for (name, version) in map {
                    if let Some(ver) = version.as_str() {
                        pkgs.push(format!("{name}@{ver}"));
                    } else if let serde_json::Value::Number(num) = version {
                        pkgs.push(format!("{name}@{num}"));
                    } else {
                        pkgs.push(name);
                    }
                }
            }
            _ => {}
        }
    }

    Ok(pkgs)
}

/// A declarative package check.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PackageCheck {
    /// The name of the package.
    pub name: String,
    /// The check command or requirement.
    pub check: String
}

/// A value that can be a single string or a map of platform-specific strings.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum PlatformOrString {
    /// A simple string value.
    String(String),
    /// A map of platform names to string values.
    Platform(HashMap<String, String>)
}

/// A value that can be a list of strings or a map of platform-specific string
/// lists.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum PlatformOrStringVec {
    /// A simple list of strings.
    StringVec(Vec<String>),
    /// A map of platform names to lists of strings.
    Platform(HashMap<String, Vec<String>>)
}

/// A value that can be an environment map or a map of platform-specific
/// environment maps.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum PlatformOrEnvMap {
    /// A simple environment map.
    EnvMap(HashMap<String, String>),
    /// A map of platform names to environment maps.
    Platform(HashMap<String, HashMap<String, String>>)
}

impl Default for PlatformOrEnvMap {
    fn default() -> Self {
        PlatformOrEnvMap::EnvMap(HashMap::new())
    }
}

/// Specification for a declarative task/command.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CommandSpec {
    /// The name of the task.
    pub cmd: String,
    /// The command to run, potentially platform-specific.
    pub run: PlatformOrString,
    /// Environment variables for the task.
    #[serde(default)]
    pub env: PlatformOrEnvMap,
    /// List of task names this task depends on.
    #[serde(default)]
    pub depends_on: Option<Vec<String>>,
    /// List of files that contribute to the task's cache hash.
    #[serde(default)]
    pub cache_files: Option<Vec<String>>
}

/// Specification for a project environment setup.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct EnvironmentSpec {
    /// The name of the environment.
    pub name: String,
    /// The command associated with this environment.
    pub cmd: String,
    /// The commands to run to setup the environment.
    pub run: PlatformOrStringVec,
    /// Environment variables for this setup.
    #[serde(default)]
    pub env: PlatformOrEnvMap
}

/// Loads the project configuration from the current directory.
///
/// # Errors
///
/// Returns an error if no configuration file is found or if the configuration
/// is invalid.
pub fn load() -> Result<ProjectConfig> {
    let env: HashMap<String, String> = std::env::vars().collect();
    load_with_env(&env)
}

/// Loads the project configuration with a custom set of environment variables.
///
/// # Errors
///
/// Returns an error if no configuration file is found or if the configuration
/// is invalid.
pub fn load_with_env<S: ::std::hash::BuildHasher>(
    env: &HashMap<String, String, S>
) -> Result<ProjectConfig> {
    let lua_path = Path::new("zoi.lua");
    if !lua_path.exists() {
        return Err(anyhow!(
            "No 'zoi.lua' file found in the current directory."
        ));
    }

    crate::lua_config::load_zoi_lua(lua_path, env)
}

/// Finds the nearest directory, `start` or one of its parents, holding a
/// `zoi.lua`.
pub fn find_project_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join("zoi.lua").is_file())
        .map(Path::to_path_buf)
}

/// Loads the `zoi.lua` in `root` with the process environment as `ENV`.
///
/// # Errors
///
/// Returns an error if the file is missing or cannot be evaluated.
pub fn load_from(root: &Path) -> Result<ProjectConfig> {
    let env: HashMap<String, String> = std::env::vars().collect();
    crate::lua_config::load_zoi_lua(&root.join("zoi.lua"), &env)
}

/// The scope a project install goes to when no scope is given, with
/// `project.config.local` taken into account: the project's store, or the
/// global scope when the project sets `local = false`. Outside a project,
/// the global scope.
///
/// A `zoi.lua` that cannot be evaluated keeps the project scope: the install
/// that follows reports the error.
pub fn resolve_fallback_scope() -> Scope {
    if !Path::new("zoi.lua").exists() {
        return zoi_core::utils::resolve_fallback_scope();
    }
    load().map_or(Scope::Project, |config| config.package_scope())
}

impl ProjectConfig {
    /// The scope the project's packages are installed into:
    /// `./.zoi/pkgs` unless `project.config.local` is `false`.
    pub fn package_scope(&self) -> Scope {
        if self.config.local {
            Scope::Project
        } else {
            zoi_core::utils::resolve_global_scope()
        }
    }

    /// The `packages({...})` entry that declares `repo/name` (and `sub`,
    /// when given).
    ///
    /// The entry for the sub-package wins over the base package's, which
    /// also covers the sub-packages it lists in `sub_packages`. Keys may be
    /// written with or without the registry handle and `@repo/`.
    pub fn package_spec(
        &self,
        repo: &str,
        name: &str,
        sub: Option<&str>
    ) -> Option<&PackageSpec> {
        /// `(repo, name, sub)` of a `packages({...})` key, without the
        /// handle and version.
        fn key_parts(key: &str) -> (&str, &str, Option<&str>) {
            let key = key.strip_prefix('#').map_or(key, |rest| {
                rest.split_once('@').map_or(rest, |(_, after)| after)
            });
            let key = key.strip_prefix('@').unwrap_or(key);
            let (repo, rest) = key.rsplit_once('/').unwrap_or(("", key));
            let rest = rest.split('@').next().unwrap_or(rest);
            match rest.split_once(':') {
                Some((name, sub)) => (repo, name, Some(sub)),
                None => (repo, rest, None)
            }
        }
        let matches = |want_sub: Option<&str>| {
            self.pkgs_v2.iter().find_map(|(key, spec)| {
                let (key_repo, key_name, key_sub) = key_parts(key);
                (key_name.eq_ignore_ascii_case(name)
                    && (key_repo.is_empty()
                        || key_repo.eq_ignore_ascii_case(repo))
                    && key_sub == want_sub)
                    .then_some(spec)
            })
        };
        sub.and_then(|sub| matches(Some(sub)))
            .or_else(|| matches(None))
    }

    /// Makes the registries `zoi.lua` declares available to package
    /// resolution in this project, through the project's
    /// `.zoi/pkgs/config.yaml`: a `type = "set"` registry becomes its default
    /// registry, the others (`type = "added"`, the default) added
    /// registries, reached as `#handle@repo/name`.
    ///
    /// The entries written are recorded in `.zoi/pkgs/project-registries.json`
    /// and replaced on the next call, so a registry removed from `zoi.lua`
    /// stops being used. Entries the user wrote into `config.yaml` are kept.
    /// The registries themselves are fetched by `zoi sync --local`.
    ///
    /// # Errors
    ///
    /// Returns an error for an unknown registry type, more than one `set`
    /// registry, or when the files cannot be read or written.
    pub fn apply_registries(&self, root: &Path) -> Result<()> {
        let mut default_registry = None;
        let mut added = Vec::new();
        let mut handles: Vec<&String> = self.registries.keys().collect();
        handles.sort();
        for handle in handles {
            let Some(spec) = self.registries.get(handle) else {
                continue;
            };
            zoi_core::utils::validate_registry_handle(handle).map_err(|e| {
                anyhow!("Invalid registry handle '{handle}' in zoi.lua: {e}")
            })?;
            let registry = zoi_core::types::Registry {
                handle: handle.clone(),
                url: spec.url.clone(),
                ..Default::default()
            };
            match spec.registry_type.as_deref() {
                None | Some("added") => added.push(registry),
                Some("set") => {
                    if default_registry.is_some() {
                        return Err(anyhow!(
                            "zoi.lua sets more than one registry with type = \
                             \"set\"; only one can be the project's default \
                             registry."
                        ));
                    }
                    default_registry = Some(registry);
                }
                Some(other) => {
                    return Err(anyhow!(
                        "Registry '{handle}' in zoi.lua has unknown type \
                         '{other}' (expected \"set\" or \"added\")."
                    ));
                }
            }
        }

        let pkgs_dir = root.join(".zoi").join("pkgs");
        let config_path = pkgs_dir.join("config.yaml");
        let state_path = pkgs_dir.join("project-registries.json");
        let previous: ManagedRegistries = fs::read_to_string(&state_path)
            .ok()
            .and_then(|content| serde_json::from_str(&content).ok())
            .unwrap_or_default();
        if previous.is_empty() && default_registry.is_none() && added.is_empty()
        {
            return Ok(());
        }

        let mut document: serde_yaml::Mapping =
            match fs::read_to_string(&config_path) {
                Ok(content) if !content.trim().is_empty() => {
                    serde_yaml::from_str(&content).map_err(|e| {
                        anyhow!(
                            "Failed to parse {}: {e}",
                            config_path.display()
                        )
                    })?
                }
                _ => serde_yaml::Mapping::new()
            };
        let added_key = serde_yaml::Value::from("added_registries");
        let default_key = serde_yaml::Value::from("default_registry");

        let mut added_list: Vec<zoi_core::types::Registry> = document
            .get(&added_key)
            .cloned()
            .map(serde_yaml::from_value)
            .transpose()?
            .unwrap_or_default();
        added_list
            .retain(|registry| !previous.added.contains(&registry.handle));
        added_list.extend(added.iter().cloned());
        if added_list.is_empty() {
            document.remove(&added_key);
        } else {
            document.insert(added_key, serde_yaml::to_value(&added_list)?);
        }

        let current_default = document
            .get(&default_key)
            .and_then(|value| value.get("handle"))
            .and_then(serde_yaml::Value::as_str)
            .map(ToString::to_string);
        if let Some(registry) = &default_registry {
            document.insert(default_key, serde_yaml::to_value(registry)?);
        } else if previous.default.is_some()
            && previous.default == current_default
        {
            document.remove(&default_key);
        }

        fs::create_dir_all(&pkgs_dir)?;
        if document.is_empty() {
            if config_path.exists() {
                fs::remove_file(&config_path)?;
            }
        } else {
            fs::write(&config_path, serde_yaml::to_string(&document)?)?;
        }
        let managed = ManagedRegistries {
            default: default_registry.map(|registry| registry.handle),
            added: added.into_iter().map(|registry| registry.handle).collect()
        };
        if managed.is_empty() {
            if state_path.exists() {
                fs::remove_file(&state_path)?;
            }
        } else {
            fs::write(&state_path, serde_json::to_string_pretty(&managed)?)?;
        }
        Ok(())
    }
}

/// The registry entries [`ProjectConfig::apply_registries`] wrote into a
/// project's `config.yaml`, so they can be replaced later.
#[derive(Debug, Serialize, Deserialize, Default)]
struct ManagedRegistries {
    /// The handle written as the default registry, if any.
    #[serde(default)]
    default: Option<String>,
    /// The handles written as added registries.
    #[serde(default)]
    added: Vec<String>
}

impl ManagedRegistries {
    /// Whether nothing was written.
    fn is_empty(&self) -> bool {
        self.default.is_none() && self.added.is_empty()
    }
}

/// Finds the line index that opens the top-level `packages({...})` block.
///
/// Matches the opening line (e.g. `packages({`) as well as a single-line block
/// (`packages({})` or `packages({ ["a"] = { version = "1" } })`). The `=` of a
/// keyed entry must not disqualify the line, otherwise a one-line block with a
/// version pin reads as "no block here" and gets duplicated on the next edit.
fn find_packages_block_open(lines: &[&str]) -> Option<usize> {
    lines.iter().position(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("packages(") && trimmed.contains('{')
    })
}

/// Extracts the package spec from a plain `packages({...})` entry line.
///
/// Only simple string entries (e.g. `"@core/eza",`) are considered. Keyed
/// entries like `["@core/fzf"] = {...}` are handled separately by
/// [`keyed_package_entry`], because they span multiple lines.
fn plain_package_entry(line: &str) -> Option<String> {
    let trimmed = line.trim().trim_end_matches(',').trim();
    if !trimmed.starts_with('"') || trimmed.contains('=') {
        return None;
    }
    let inner = trimmed.trim_matches('"');
    if inner.is_empty() || inner.contains('"') {
        return None;
    }
    Some(inner.to_string())
}

/// Extracts the package spec from a keyed entry's opening line.
///
/// A keyed entry opens with the package spec as a quoted key, e.g.
/// `["@core/fzf"] = {`, and its body continues until the matching close. Only
/// the opening line carries the spec, so callers that need to match on the key
/// must read this instead of [`plain_package_entry`].
fn keyed_package_entry(line: &str) -> Option<String> {
    let trimmed = line.trim().trim_end_matches(',').trim();
    let rest = trimmed.strip_prefix('[')?;
    let (key, after) = rest.split_once(']')?;
    // A `= {` after the key is what makes this an entry rather than some other
    // indexed construct in the block.
    let after = after.trim();
    if !(after.starts_with('=') && after[1..].trim_start().starts_with('{')) {
        return None;
    }
    let key = key.trim();
    let inner = key.strip_prefix('"')?.strip_suffix('"')?;
    if inner.is_empty() {
        return None;
    }
    Some(inner.to_string())
}

/// Extracts the package spec from a `packages({...})` entry, in either shape.
fn any_package_entry(line: &str) -> Option<String> {
    plain_package_entry(line).or_else(|| keyed_package_entry(line))
}

/// Collects every package spec already declared in a `packages({...})` block.
///
/// Handles the multi-line shape (one entry per line) and the single-line shape
/// (all entries on the `packages({...})` line) so that callers deduplicate
/// against both.
fn collect_existing_entries(lines: &[String]) -> Vec<String> {
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let open_idx = find_packages_block_open(&refs);

    let mut entries = Vec::new();
    for (idx, line) in refs.iter().enumerate() {
        match open_idx {
            // The opening line of a single-line block carries every entry.
            Some(open) if open == idx && line.contains('}') => {
                let trimmed = line.trim();
                let start = trimmed.find('{').map_or(0, |i| i + 1);
                let end = trimmed.rfind('}').unwrap_or(trimmed.len());
                if let Some(inner) = trimmed.get(start..end) {
                    for part in split_top_level(inner) {
                        if let Some(entry) = any_package_entry(part) {
                            entries.push(entry);
                        }
                    }
                }
            }
            // Otherwise the entry, if any, is the line itself.
            _ => {
                if let Some(entry) = any_package_entry(line) {
                    entries.push(entry);
                }
            }
        }
    }
    entries
}

/// Splits the inside of a single-line `packages({...})` block on its top-level
/// commas.
///
/// A naive `split(',')` breaks a keyed entry, whose options legitimately
/// contain commas of their own (`dependencies = { runtime = {"a", "b"} }`).
/// Commas nested inside braces, brackets or quotes are therefore left alone.
fn split_top_level(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0usize;

    for (idx, ch) in inner.char_indices() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(inner.get(start..idx).unwrap_or_default());
                start = idx + 1;
            }
            _ => {}
        }
    }
    if let Some(tail) = inner.get(start..) {
        parts.push(tail);
    }
    parts
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

/// Compares two package specs for identity.
///
/// Specs are compared on the parsed name and sub-package rather than as raw
/// strings, so `@core/eza:1.0.0` matches `@core/eza`. The sub-package is
/// significant: `eza` and `eza:icons` are different installable things, and
/// the loader keeps them as separate entries.
fn same_package(a: &str, b: &str) -> bool {
    match (
        zoi_resolver::resolve::parse_source_string(a),
        zoi_resolver::resolve::parse_source_string(b)
    ) {
        (Ok(a_req), Ok(b_req)) => {
            a_req.name == b_req.name && a_req.sub_package == b_req.sub_package
        }
        // Unparseable specs (bare paths, for instance) fall back to an exact
        // match rather than guessing.
        _ => a == b
    }
}

/// Decides whether an entry should be removed given what was uninstalled.
///
/// Uninstalling a base package removes every sub-package belonging to it,
/// matching `zoi uninstall` on disk. Uninstalling `name:sub` removes only that
/// sub-package and leaves both the base entry and its sibling sub-packages
/// alone.
fn entry_matches_removal(entry: &str, removal: &str) -> bool {
    let Ok(entry_req) = zoi_resolver::resolve::parse_source_string(entry)
    else {
        return entry == removal;
    };
    let Ok(removal_req) = zoi_resolver::resolve::parse_source_string(removal)
    else {
        return entry == removal;
    };

    if entry_req.name != removal_req.name {
        return false;
    }

    match removal_req.sub_package {
        // A base-package uninstall cascades to its sub-packages.
        None => true,
        // A targeted sub-package uninstall only touches that sub-package.
        Some(ref sub) => entry_req.sub_package.as_deref() == Some(sub.as_str())
    }
}

/// Adds packages to the `packages({...})` block of the `zoi.lua`
/// configuration file, creating the block when missing.
///
/// # Errors
///
/// Returns an error if no `zoi.lua` file exists or if it cannot be read or
/// written.
pub fn add_packages_to_config(packages: &[String]) -> Result<()> {
    let config_path = Path::new("zoi.lua");
    if !config_path.exists() {
        return Err(anyhow!(
            "No 'zoi.lua' file found in the current directory."
        ));
    }

    let content = fs::read_to_string(config_path)?;
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();

    // A package counts as present in either entry shape. Checking only plain
    // string entries would add a duplicate next to an existing keyed entry,
    // leaving the same package declared twice in a Lua table - where the
    // later key silently wins.
    //
    // A single-line block holds all its entries on one line, so the line
    // itself is not an entry and its contents have to be read separately.
    let existing: Vec<String> = collect_existing_entries(&lines);

    let mut missing: Vec<&String> = packages
        .iter()
        .filter(|package| !existing.iter().any(|e| same_package(e, package)))
        .collect();

    if missing.is_empty() {
        return Ok(());
    }

    let new_entries: Vec<String> = missing
        .drain(..)
        .map(|package| format!("    \"{package}\","))
        .collect();

    if let Some(open_idx) = find_packages_block_open(
        &lines.iter().map(String::as_str).collect::<Vec<_>>()
    ) && let Some(open_line) =
        lines.get(open_idx).map(|line| line.trim().to_string())
    {
        if open_line.contains('}') {
            // Single-line block (e.g. `packages({"a"})`): expand it,
            // preserving the existing entries verbatim.
            let start = open_line.find('{').map_or(0, |i| i + 1);
            let end = open_line.rfind('}').unwrap_or(open_line.len());
            let mut inner = open_line
                .get(start..end)
                .unwrap_or_default()
                .trim()
                .to_string();
            if !inner.is_empty() && !inner.ends_with(',') {
                inner.push(',');
            }
            let mut replacement = vec!["packages({".to_string()];
            if !inner.is_empty() {
                replacement.push(format!("    {inner}"));
            }
            replacement.extend(new_entries);
            replacement.push("})".to_string());
            lines.splice(open_idx..=open_idx, replacement);
        } else {
            for (insert_at, entry) in (open_idx + 1..).zip(new_entries) {
                lines.insert(insert_at, entry);
            }
        }
    } else {
        if !lines.is_empty()
            && !lines.last().is_none_or(std::string::String::is_empty)
        {
            lines.push(String::new());
        }
        lines.push("packages({".to_string());
        lines.extend(new_entries);
        lines.push("})".to_string());
    }

    let mut new_content = lines.join("\n");
    if content.ends_with('\n') {
        new_content.push('\n');
    }
    fs::write(config_path, new_content)?;

    Ok(())
}

/// Removes package entries from the `packages({...})` block of the `zoi.lua`
/// configuration file.
///
/// Handles both entry shapes: plain string entries (`"@core/eza",`) and keyed
/// entries (`["@core/fzf"] = { ... }`) whose body spans several lines.
///
/// Uninstalling a base package removes all of its sub-package entries, which
/// mirrors what the uninstall does on disk. Uninstalling `name:sub` removes
/// only that sub-package.
///
/// # Errors
///
/// Returns an error if the `zoi.lua` file cannot be read or written. A
/// missing file is a no-op so uninstalls outside of projects keep working.
pub fn remove_packages_from_config(
    packages_to_remove: &[String]
) -> Result<()> {
    let config_path = Path::new("zoi.lua");
    if !config_path.exists() {
        return Ok(());
    }

    let content = fs::read_to_string(config_path)?;
    let lines: Vec<&str> = content.lines().collect();
    let open_idx = find_packages_block_open(&lines);

    // A line ends the packages block when it closes the call (`})`) or
    // starts another top-level block call (`tasks({`, ...).
    let is_block_end = |line: &str| {
        let trimmed = line.trim();
        trimmed == "})"
            || (trimmed.starts_with(|c: char| c.is_ascii_alphabetic())
                && trimmed.contains('('))
    };

    let is_inside_block = |idx: usize| {
        open_idx.is_some_and(|open| {
            idx > open
                && !lines.get(open + 1..idx).is_some_and(|window| {
                    window.iter().any(|l| is_block_end(l))
                })
        })
    };

    let should_remove = |entry: &str| {
        packages_to_remove
            .iter()
            .any(|removal| entry_matches_removal(entry, removal))
    };

    let mut kept = Vec::with_capacity(lines.len());
    let mut idx = 0;
    while let Some(line) = lines.get(idx).copied() {
        if Some(idx) == open_idx && line.trim().contains('}') {
            // Single-line block: drop matching entries inline. Entries can be
            // plain strings or keyed tables, and a keyed table's own options
            // may contain commas, so split only on top-level ones.
            let trimmed = line.trim().to_string();
            let start = trimmed.find('{').map_or(0, |i| i + 1);
            let end = trimmed.rfind('}').unwrap_or(trimmed.len());
            let inner = trimmed.get(start..end).unwrap_or_default();
            let remaining: Vec<&str> = split_top_level(inner)
                .into_iter()
                .filter(|part| {
                    match any_package_entry(part) {
                        Some(entry) => !should_remove(&entry),
                        // Not a package entry (a stray comment, say); leave it
                        // alone rather than silently dropping it.
                        None => true
                    }
                })
                .collect();
            let indent_len = line.len() - line.trim_start_matches(' ').len();
            kept.push(format!(
                "{}packages({{{}}})",
                line.get(..indent_len).unwrap_or_default(),
                remaining.join(", ")
            ));
            idx += 1;
            continue;
        }

        // A keyed entry opens with `["spec"] = {` and its body continues until
        // the braces balance. The whole entry has to go, not just the opening
        // line, so track the nesting depth and skip the body too.
        if is_inside_block(idx)
            && let Some(entry) = keyed_package_entry(line)
        {
            if should_remove(&entry) {
                let mut depth = 0i32;
                while let Some(entry_line) = lines.get(idx) {
                    depth += entry_line.matches('{').count() as i32;
                    depth -= entry_line.matches('}').count() as i32;
                    idx += 1;
                    if depth <= 0 {
                        break;
                    }
                }
                continue;
            }
            kept.push((*line).to_string());
            idx += 1;
            continue;
        }

        if is_inside_block(idx)
            && let Some(entry) = plain_package_entry(line)
            && should_remove(&entry)
        {
            idx += 1;
            continue;
        }

        kept.push((*line).to_string());
        idx += 1;
    }

    let mut new_content = kept.join("\n");
    if content.ends_with('\n') {
        new_content.push('\n');
    }
    fs::write(config_path, new_content)?;

    Ok(())
}
