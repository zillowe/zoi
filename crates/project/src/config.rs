use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use zoi_core::types::Scope;

pub use crate::edit::{add_packages_to_config, remove_packages_from_config};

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
    /// available as `#handle@repo/name`. `"set"` does the same, with a
    /// warning: a project cannot replace the user's default registry.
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
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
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
    /// Commands that check that a package is there (`checks({ ... })`).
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
    pub cache_files: Option<Vec<String>>,
    /// Patterns of the files the task makes: one that matches nothing makes
    /// an up-to-date task run again. Left out when empty, so the hash of the
    /// tasks in existing lockfiles stays the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>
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

/// The environment Zoi was started with. Variables that are not valid
/// UTF-8 are left out: Lua code could not use them, and one of them must not
/// stop every command.
pub fn process_env() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| {
            let mut name = name.into_string().ok()?;
            // Windows calls it `Path`, and does not tell the two apart.
            if cfg!(windows) && name.eq_ignore_ascii_case("PATH") {
                name.make_ascii_uppercase();
            }
            Some((name, value.into_string().ok()?))
        })
        .collect()
}

/// Loads the project configuration from the current directory.
///
/// # Errors
///
/// Returns an error if no configuration file is found or if the configuration
/// is invalid.
pub fn load() -> Result<ProjectConfig> {
    load_with_env(&process_env())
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
        zoi_core::utils::current_dir()?;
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
    crate::lua_config::load_zoi_lua(&root.join("zoi.lua"), &process_env())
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
    /// resolution, as `#handle@repo/name`, for the rest of this process.
    ///
    /// Only when the user approved the project with `zoi env allow`; else
    /// they are ignored, saying so. Nothing is written, they come without
    /// trusted keys, and `type = "set"` does not replace the default
    /// registry. They are fetched by `zoi sync --local`.
    ///
    /// # Errors
    ///
    /// Returns an error if the approvals cannot be read, for an unknown
    /// registry type or for an invalid handle.
    pub fn apply_registries(&self) -> Result<()> {
        if !self.registries.is_empty()
            && !crate::trust::is_approved(Path::new("."))?
        {
            eprintln!(
                "Warning: ignoring the registries in zoi.lua: the project is \
                 not approved. Run 'zoi env allow' if you trust it."
            );
            zoi_core::config::set_project_registries(Vec::new());
            return Ok(());
        }
        zoi_core::config::set_project_registries(
            self.declared_registries(true)?
        );
        Ok(())
    }

    /// The registries `zoi.lua` declares, as a project may add them.
    /// `verbose` tells about a `type = "set"`, which is not followed.
    ///
    /// # Errors
    ///
    /// Returns an error for an unknown registry type or an invalid handle.
    fn declared_registries(
        &self,
        verbose: bool
    ) -> Result<Vec<zoi_core::types::Registry>> {
        let mut registries = Vec::new();
        let mut handles: Vec<&String> = self.registries.keys().collect();
        handles.sort();
        for handle in handles {
            let Some(spec) = self.registries.get(handle) else {
                continue;
            };
            zoi_core::utils::validate_registry_handle(handle).map_err(|e| {
                anyhow!("Invalid registry handle '{handle}' in zoi.lua: {e}")
            })?;
            match spec.registry_type.as_deref() {
                None | Some("added") => {}
                Some("set") if !verbose => {}
                Some("set") => eprintln!(
                    "Warning: registry '{handle}' in zoi.lua has type = \
                     \"set\", but a project cannot replace your default \
                     registry. Name its packages as #{handle}@repo/name."
                ),
                Some(other) => {
                    return Err(anyhow!(
                        "Registry '{handle}' in zoi.lua has unknown type \
                         '{other}' (expected \"added\")."
                    ));
                }
            }
            registries.push(zoi_core::types::Registry {
                handle: handle.clone(),
                url: spec.url.clone(),
                ..Default::default()
            });
        }
        Ok(registries)
    }
}

/// Makes the registries of the project in the current directory available to
/// package resolution, when the user approved it
/// ([`ProjectConfig::apply_registries`]). Does nothing, silently, for any
/// other project, and for a `zoi.lua` that is not valid: the commands that
/// need it say so.
pub fn apply_approved_registries() {
    if !crate::trust::is_approved(Path::new(".")).unwrap_or(false) {
        return;
    }
    if let Ok(config) = load()
        && !config.registries.is_empty()
        && let Ok(registries) = config.declared_registries(false)
    {
        zoi_core::config::set_project_registries(registries);
    }
}
