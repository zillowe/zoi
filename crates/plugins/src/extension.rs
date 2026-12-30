use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use mlua::LuaSerdeExt;
use zoi_core::{config, pgp, types};
use zoi_hooks as hooks;
use zoi_lua;
use zoi_resolver::{local, resolve};

use crate::PluginManager;

/// Filename used to store the persistent state of an extension.
const EXTENSION_STATE_FILE: &str = "extension-state.yaml";

/// Represents the persistent state of an installed extension, allowing for
/// rollbacks.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct ExtensionState {
    /// The default registry configuration before the extension was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_default_registry: Option<types::Registry>,
    /// The path to the project file created by the extension, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_file_path: Option<PathBuf>,
    /// The hash of the project file as the extension wrote it, so removing
    /// the extension keeps a file the user has edited since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_file_hash: Option<String>,
    /// Metadata about the installed extension itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installed_extension: Option<types::ExtensionInfo>,
    /// The user configuration's `repos` list before the extension added
    /// repositories (often empty: the registry's defaults).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_user_repos: Option<Vec<String>>,
    /// The repositories active before the extension added any: what an
    /// empty user list was filled with when the first one was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_active_repos: Option<Vec<String>>,
    /// The names of the extension's PGP keys that were stored before it was
    /// added: they are the user's and stay when it is removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous_keys: Vec<String>
}

/// Returns the path to the extension state file for a given manifest.
fn get_extension_state_path(
    manifest: &types::InstallManifest
) -> Result<PathBuf> {
    let version_dir = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )?;
    Ok(version_dir.join(EXTENSION_STATE_FILE))
}

/// Writes the extension state to disk.
fn write_extension_state(
    manifest: &types::InstallManifest,
    extension_state: &ExtensionState
) -> Result<()> {
    let state_path = get_extension_state_path(manifest)?;
    fs::write(state_path, serde_yaml::to_string(extension_state)?)?;
    Ok(())
}

/// Reads the extension state from disk, if it exists.
fn read_extension_state(
    manifest: &types::InstallManifest
) -> Result<Option<ExtensionState>> {
    let state_path = get_extension_state_path(manifest)?;
    if !state_path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(state_path)?;
    Ok(Some(serde_yaml::from_str(&content)?))
}

/// Restores the default registry to its previous state, unless another one
/// was chosen after the extension set `added_registry_url`.
fn restore_default_registry(
    saved_state: Option<&ExtensionState>,
    added_registry_url: &str
) -> Result<()> {
    // A built-in registry can be named by its handle.
    let still_set =
        config::read_user_config()?
            .default_registry
            .is_some_and(|registry| {
                registry.url == added_registry_url
                    || registry.handle == added_registry_url
            });
    if !still_set {
        return Ok(());
    }
    config::set_user_default_registry(
        saved_state.and_then(|state| state.previous_default_registry.clone())
    )
}

/// Checks if the extension state contains any data that needs to be persisted.
fn extension_state_requires_persistence(
    extension_state: &ExtensionState
) -> bool {
    extension_state.previous_default_registry.is_some()
        || extension_state.project_file_path.is_some()
        || extension_state.installed_extension.is_some()
}

/// Returns the path to the project file, either from saved state or the
/// default.
fn get_project_file_path(saved_state: Option<&ExtensionState>) -> PathBuf {
    saved_state
        .and_then(|state| state.project_file_path.clone())
        .unwrap_or_else(|| PathBuf::from("zoi.lua"))
}

/// Hashes a project file's content the way [`ExtensionState`] records it.
fn project_content_hash(content: &str) -> String {
    zoi_core::hash::calculate_string_hash(
        content,
        zoi_core::hash::DEFAULT_ALGORITHM
    )
}

/// Rejects a plugin or hook name that is not a single file name: it becomes
/// `<name>.lua` or `<name>.hook.yaml` in Zoi's plugin or hook directory, and
/// a `/`, `\\` or `..` would place (and later delete) a file elsewhere.
///
/// # Errors
///
/// Returns an error if the name is empty, `.` or `..`, or contains a path
/// separator or a NUL byte.
fn validate_change_name(kind: &str, name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
    {
        return Err(anyhow!(
            "Invalid {kind} name '{name}' in extension: it must be a single \
             file name, without '/', '\\' or '..'."
        ));
    }
    Ok(())
}

/// Refuses to replace a plugin or hook the user already has.
///
/// # Errors
///
/// Returns an error if there is something at `path`.
fn ensure_not_there(kind: &str, name: &str, path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok() {
        return Err(anyhow!(
            "There already is a {kind} '{name}' ({}). Remove or rename it \
             first.",
            path.display()
        ));
    }
    Ok(())
}

/// Extracts the repository name from a git URL.
fn get_repo_name_from_url(url: &str) -> &str {
    url.trim_end_matches('/')
        .split('/')
        .next_back()
        .unwrap_or_default()
        .trim_end_matches(".git")
}

/// Takes the repository `added` out of the user's `repos` list again.
///
/// When the list was empty before (the registry's defaults) and what is
/// left is exactly what was active then (what the list was filled with
/// when the repository was added), it goes back to empty, so the registry
/// decides again; a list the user changed since is only rid of `added`.
fn restore_user_repos(
    added: &str,
    previous: &[String],
    previous_active: Option<&[String]>
) -> Result<()> {
    let added = added.to_lowercase();
    let mut repos = config::read_user_repos()?;
    repos.retain(|repo| *repo != added || previous.contains(repo));
    if previous.is_empty() {
        let mut left: Vec<&String> = repos.iter().collect();
        left.sort();
        left.dedup();
        let mut active: Vec<&String> =
            previous_active.unwrap_or_default().iter().collect();
        active.sort();
        active.dedup();
        if left == active {
            repos.clear();
        }
    }
    config::write_user_repos(repos)
}

/// Reverts a specific change made by an extension.
fn revert_extension_change(
    change: &types::ExtensionChange,
    saved_state: Option<&ExtensionState>
) -> Result<()> {
    match change {
        types::ExtensionChange::RepoGit { add } => {
            let repo_name = get_repo_name_from_url(add);
            if !repo_name.is_empty() {
                config::remove_git_repo(repo_name)?;
            }
        }
        types::ExtensionChange::RegistryRepo { add } => {
            restore_default_registry(saved_state, add)?;
        }
        types::ExtensionChange::RegistryAdd { add } => {
            config::remove_added_registry(add)?;
        }
        types::ExtensionChange::RepoAdd { add } => {
            match saved_state.and_then(|state| {
                state
                    .previous_user_repos
                    .as_ref()
                    .map(|user| (user, state.previous_active_repos.as_deref()))
            }) {
                Some((previous, active)) => {
                    restore_user_repos(add, previous, active)?;
                }
                None => config::remove_repo(add)?
            }
        }
        types::ExtensionChange::Project { add } => {
            let project_file_path = get_project_file_path(saved_state);
            if project_file_path.exists() {
                let written = saved_state
                    .and_then(|state| state.project_file_hash.clone())
                    .unwrap_or_else(|| project_content_hash(add));
                let current = fs::read_to_string(&project_file_path)
                    .map(|content| project_content_hash(&content))
                    .unwrap_or_default();
                if current == written {
                    fs::remove_file(project_file_path)?;
                } else {
                    eprintln!(
                        "Keeping '{}': it was changed after the extension \
                         created it.",
                        project_file_path.display()
                    );
                }
            }
        }
        types::ExtensionChange::Pgp { name, key: _ } => {
            if saved_state
                .is_some_and(|state| state.previous_keys.contains(name))
            {
                println!("Keeping PGP key '{name}': it was there before.");
            } else {
                pgp::remove_key_by_name(name)?;
            }
        }
        types::ExtensionChange::Plugin { name, script: _ } => {
            validate_change_name("plugin", name)?;
            let plugin_dir = crate::get_plugin_dir()?;
            let plugin_path = plugin_dir.join(format!("{name}.lua"));
            if plugin_path.exists() {
                fs::remove_file(plugin_path)?;
            }
        }
        types::ExtensionChange::Hook { name, content: _ } => {
            validate_change_name("hook", name)?;
            let hooks_dir = hooks::global::get_user_hooks_dir()?;
            let hook_path = hooks_dir.join(format!("{name}.hook.yaml"));
            if hook_path.exists() {
                fs::remove_file(hook_path)?;
            }
        }
    }
    Ok(())
}

/// What `change` does, for the user to read before it is made. What the
/// extension names is quoted, so it cannot write to the terminal.
fn describe_change(change: &types::ExtensionChange) -> String {
    match change {
        types::ExtensionChange::RepoGit { add } => {
            format!("Add the git repository {add:?} as a source of packages")
        }
        types::ExtensionChange::RegistryRepo { add } => format!(
            "Replace your default registry, where packages come from, by \
             {add:?}"
        ),
        types::ExtensionChange::RegistryAdd { add } => {
            format!("Add the registry {add:?}")
        }
        types::ExtensionChange::RepoAdd { add } => {
            format!("Activate the repository {add:?}")
        }
        types::ExtensionChange::Project { add: _ } => {
            "Create a zoi.lua in the current directory".to_string()
        }
        types::ExtensionChange::Pgp { name, key } => {
            format!("Add the PGP key {name:?} from {key:?} to your keyring")
        }
        types::ExtensionChange::Plugin { name, script: _ } => {
            format!("Install the plugin {name:?}, code that Zoi runs")
        }
        types::ExtensionChange::Hook { name, content: _ } => format!(
            "Install the global hook {name:?}, which runs a command when \
             packages change"
        )
    }
}

/// Something an extension does, in words.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Change {
    /// The type its recipe gives it, such as `repo-add`.
    #[serde(rename = "type")]
    pub kind: String,
    /// What it does.
    pub about: String
}

/// An extension and what it does.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Extension {
    /// Its name.
    pub name: String,
    /// What names it to `zoi extension`.
    pub source: String,
    /// Its version.
    pub version: String,
    /// A line about it.
    pub description: String,
    /// What it changes.
    pub changes: Vec<Change>
}

/// The `changes` of an extension in words.
fn in_words(changes: &[types::ExtensionChange]) -> Vec<Change> {
    changes
        .iter()
        .map(|change| Change {
            kind: serde_json::to_value(change)
                .ok()
                .and_then(|value| {
                    Some(value.get("type")?.as_str()?.to_string())
                })
                .unwrap_or_default(),
            about: describe_change(change)
        })
        .collect()
}

/// The extensions that were added. No recipe is run.
///
/// # Errors
///
/// Returns an error if what is installed cannot be read.
pub fn added() -> Result<Vec<Extension>> {
    let mut found: Vec<Extension> = local::get_installed_packages()?
        .into_iter()
        .filter(|manifest| {
            manifest.package_type == types::PackageType::Extension
        })
        .map(|manifest| {
            let changes = read_extension_state(&manifest)
                .ok()
                .flatten()
                .and_then(|state| state.installed_extension)
                .map(|info| in_words(&info.changes))
                .unwrap_or_default();
            Extension {
                source: local::installed_manifest_source(&manifest),
                name: manifest.name,
                version: manifest.version,
                description: manifest.description,
                changes
            }
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// What adding the extension `ext_name` would change. Everything adding it
/// checks is checked, and nothing is changed.
///
/// # Errors
///
/// Returns an error if it could not be added.
pub fn look_at(ext_name: &str, yes: bool) -> Result<Extension> {
    let checked = check(ext_name, yes)?;
    Ok(Extension {
        name: checked.pkg.name,
        source: ext_name.to_string(),
        version: checked.pkg.version.unwrap_or_default(),
        description: checked.pkg.description,
        changes: in_words(&checked.info.changes)
    })
}

/// An extension that can be added.
struct Checked {
    /// Its package.
    pkg: types::Package,
    /// Its recipe.
    recipe: PathBuf,
    /// The handle of the registry it is from.
    registry_handle: Option<String>,
    /// The type of the repository it is from.
    repo_type: Option<String>,
    /// What it changes.
    info: types::ExtensionInfo,
    /// The names of its keys that are there already.
    previous_keys: Vec<String>
}

/// Lists what an extension from the recipe at `recipe` changes and asks
/// whether to go on.
///
/// # Errors
///
/// Returns an error if there is no terminal to ask on.
fn confirm_changes(
    changes: &[types::ExtensionChange],
    recipe: &Path
) -> Result<bool> {
    println!("This extension makes these changes:");
    for change in changes {
        println!("  - {}", describe_change(change));
    }
    println!("They are written out in {}", recipe.display());
    // The test suite has no terminal and answers "no".
    if !std::io::stdin().is_terminal() && std::env::var_os("ZOI_TEST").is_none()
    {
        return Err(anyhow!(
            "Adding an extension needs a confirmation, but there is no \
             terminal to ask on. Nothing was changed. Use --yes (-y) to go on \
             without being asked."
        ));
    }
    Ok(zoi_core::utils::ask_for_confirmation(
        "Add this extension?",
        false
    ))
}

/// Finds the extension `ext_name` and checks that it can be added.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved or is no extension, if
/// it was added already, or if it names something that is there or cannot be.
fn check(ext_name: &str, yes: bool) -> Result<Checked> {
    let (pkg, _, _, recipe, registry_handle, repo_type, _) =
        resolve::resolve_package_and_version(ext_name, None, false, yes)?;

    if pkg.package_type != types::PackageType::Extension {
        return Err(anyhow!("'{ext_name}' is not an extension package."));
    }

    // Adding it again would overwrite the state that removing it restores
    // from (the default registry it replaced, the project file it wrote).
    for scope in [
        types::Scope::Project,
        types::Scope::User,
        types::Scope::System
    ] {
        if let Some(installed) = local::is_package_installed(
            &pkg.name,
            Some(pkg.repo.as_str()),
            None,
            scope
        )? && installed.package_type == types::PackageType::Extension
        {
            return Err(anyhow!(
                "Extension '{}' is already added. Remove it first with 'zoi \
                 extension remove {}'.",
                pkg.name,
                pkg.name
            ));
        }
    }

    let Some(info) = pkg.extension.clone() else {
        return Err(anyhow!(
            "'{ext_name}' is an extension package but contains no extension \
             data."
        ));
    };
    if info.extension_type != "zoi" {
        return Err(anyhow!(
            "Unsupported extension type: {}",
            info.extension_type
        ));
    }
    // Checked before anything is applied, so a bad name changes nothing.
    let mut previous_keys = Vec::new();
    for change in &info.changes {
        match change {
            types::ExtensionChange::Plugin { name, .. } => {
                validate_change_name("plugin", name)?;
                let dir = crate::get_plugin_dir()?;
                let path = dir.join(format!("{name}.lua"));
                ensure_not_there("plugin", name, &path)?;
            }
            types::ExtensionChange::Hook { name, .. } => {
                validate_change_name("hook", name)?;
                let dir = hooks::global::get_user_hooks_dir()?;
                let path = dir.join(format!("{name}.hook.yaml"));
                ensure_not_there("hook", name, &path)?;
            }
            types::ExtensionChange::Pgp { name, .. } => {
                pgp::validate_key_name(name)?;
                if pgp::get_pgp_dir()?.join(format!("{name}.asc")).exists() {
                    previous_keys.push(name.clone());
                }
            }
            _ => {}
        }
    }
    Ok(Checked {
        pkg,
        recipe,
        registry_handle,
        repo_type,
        info,
        previous_keys
    })
}

/// Installs an extension, applying its declared changes to the system and
/// registry configuration. Unless `yes` is set, it lists them and asks first.
///
/// # Errors
///
/// Returns an error if there is no terminal to ask on, if the extension
/// package cannot be resolved, if it's not an extension package, or if
/// applying any of the changes fails.
pub fn add(
    ext_name: &str,
    yes: bool,
    plugin_manager: Option<&PluginManager>
) -> Result<()> {
    println!("Adding extension: {ext_name}");

    let Checked {
        pkg,
        recipe: pkg_lua_path,
        registry_handle,
        repo_type,
        info: extension_info,
        previous_keys
    } = check(ext_name, yes)?;
    if !yes && !confirm_changes(&extension_info.changes, &pkg_lua_path)? {
        println!("Nothing was changed.");
        return Ok(());
    }

    // Only now: a plugin's hook can change things, and the checks and the
    // user have agreed.
    if let Some(pm) = plugin_manager {
        let v = pm
            .lua
            .to_value(&pkg)
            .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
        pm.trigger_hook("on_pre_extension_add", Some(&v))?;
    }

    let has_registry_repo_change =
        extension_info.changes.iter().any(|change| {
            matches!(change, types::ExtensionChange::RegistryRepo { .. })
        });
    let has_project_change = extension_info
        .changes
        .iter()
        .any(|change| matches!(change, types::ExtensionChange::Project { .. }));
    let has_repo_add = extension_info
        .changes
        .iter()
        .any(|change| matches!(change, types::ExtensionChange::RepoAdd { .. }));
    let (previous_user_repos, previous_active_repos) = if has_repo_add {
        (
            Some(config::read_user_repos()?),
            Some(config::read_config()?.repos)
        )
    } else {
        (None, None)
    };
    let previous_default_registry = if has_registry_repo_change {
        config::read_user_config()?.default_registry.clone()
    } else {
        None
    };
    let project_file_path = if has_project_change {
        Some(zoi_core::utils::current_dir()?.join("zoi.lua"))
    } else {
        None
    };
    let project_file_hash =
        extension_info
            .changes
            .iter()
            .rev()
            .find_map(|change| match change {
                types::ExtensionChange::Project { add } => {
                    Some(project_content_hash(add))
                }
                _ => None
            });
    let extension_state = ExtensionState {
        previous_default_registry,
        project_file_path,
        project_file_hash,
        installed_extension: Some(extension_info.clone()),
        previous_user_repos,
        previous_active_repos,
        previous_keys
    };

    let manifest = types::InstallManifest {
        name: pkg.name.clone(),
        version: pkg.version.clone().unwrap_or_default(),
        epoch: pkg.epoch,
        revision: pkg.revision.clone(),
        sub_package: None,
        repo: pkg.repo.clone(),
        repo_type: repo_type.unwrap_or_else(|| "unofficial".to_string()),
        registry_handle: registry_handle.unwrap_or_default(),
        package_type: pkg.package_type,
        description: pkg.description.clone(),
        reason: types::InstallReason::Direct,
        scope: pkg.scope,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: None,
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: vec![].into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: pkg.installed_size,
        sandbox: None,
        completions: None
    };
    let mut wrote_manifest = false;
    let mut applied_changes = Vec::new();
    let add_result = (|| -> Result<()> {
        if extension_state_requires_persistence(&extension_state) {
            local::write_manifest(&manifest)?;
            local::persist_package_source(&manifest, &pkg_lua_path)?;
            wrote_manifest = true;
            write_extension_state(&manifest, &extension_state)?;
        }

        println!("Applying extension changes...");
        for change in &extension_info.changes {
            match change {
                types::ExtensionChange::RepoGit { add } => {
                    println!("Adding git repository: {add}");
                    config::clone_git_repo(add)?;
                }
                types::ExtensionChange::RegistryRepo { add } => {
                    println!("Setting registry to: {add}");
                    config::set_default_registry(add)?;
                }
                types::ExtensionChange::RegistryAdd { add } => {
                    println!("Adding registry: {add}");
                    config::add_added_registry(add)?;
                }
                types::ExtensionChange::RepoAdd { add } => {
                    println!("Adding repository: {add}");
                    config::add_repo(add)?;
                }
                types::ExtensionChange::Project { add } => {
                    let project_file_path =
                        get_project_file_path(Some(&extension_state));
                    println!("Creating {}...", project_file_path.display());
                    if project_file_path.exists() {
                        return Err(anyhow!(
                            "A 'zoi.lua' file already exists at '{}'. Please \
                             remove it first.",
                            project_file_path.display()
                        ));
                    }
                    fs::write(&project_file_path, add)?;
                }
                types::ExtensionChange::Pgp { name, key } => {
                    println!("Adding PGP key: {name} from {key}");
                    if zoi_lua::api::is_http_url(key) {
                        pgp::add_key_from_url(key, name, false)?;
                    } else {
                        pgp::add_key_from_fingerprint(key, name, false)?;
                    }
                }
                types::ExtensionChange::Plugin { name, script } => {
                    println!("Adding plugin: {name}");
                    let plugin_dir = crate::get_plugin_dir()?;
                    fs::create_dir_all(&plugin_dir)?;
                    let plugin_path = plugin_dir.join(format!("{name}.lua"));
                    fs::write(plugin_path, script)?;
                }
                types::ExtensionChange::Hook { name, content } => {
                    println!("Adding global hook: {name}");
                    let hooks_dir = hooks::global::get_user_hooks_dir()?;
                    let hook_path = hooks_dir.join(format!("{name}.hook.yaml"));
                    fs::write(hook_path, content)?;
                }
            }
            applied_changes.push(change.clone());
        }
        if !wrote_manifest {
            local::write_manifest(&manifest)?;
            local::persist_package_source(&manifest, &pkg_lua_path)?;
            wrote_manifest = true;
        }
        Ok(())
    })();
    if let Err(error) = add_result {
        for change in applied_changes.iter().rev() {
            if let Err(rollback_error) =
                revert_extension_change(change, Some(&extension_state))
            {
                eprintln!(
                    "Warning: failed to roll back extension change \
                     {change:?}: {rollback_error}"
                );
            }
        }
        if wrote_manifest
            && let Ok(package_dir) = local::get_package_dir(
                manifest.scope,
                &manifest.registry_handle,
                &manifest.repo,
                &manifest.name
            )
        {
            let _ = fs::remove_dir_all(package_dir);
        }
        return Err(error);
    }

    // Like `on_post_install`, the hook gets the manifest just recorded.
    if let Some(pm) = plugin_manager {
        match pm.lua.to_value(&manifest) {
            Ok(v) => {
                pm.trigger_hook_nonfatal("on_post_extension_add", Some(&v));
            }
            Err(e) => eprintln!(
                "Warning: hook 'on_post_extension_add' was not run: {e}"
            )
        }
    }

    println!("Successfully added extension '{}'.", pkg.name);

    Ok(())
}

/// Uninstalls an extension and reverts all changes it made to the system and
/// configuration.
///
/// # Errors
///
/// Returns an error if the extension is not installed, if it's not an extension
/// package, or if reverting any of the changes fails.
pub fn remove(
    ext_name: &str,
    yes: bool,
    plugin_manager: Option<&PluginManager>
) -> Result<()> {
    println!("Removing extension: {ext_name}");

    let request = resolve::parse_source_string(ext_name)?;
    let mut candidates = Vec::new();
    for scope in [
        types::Scope::Project,
        types::Scope::User,
        types::Scope::System
    ] {
        candidates
            .extend(local::find_installed_manifests_matching(&request, scope)?);
    }

    if candidates.is_empty() {
        return Err(anyhow!("Extension '{ext_name}' is not installed."));
    }

    let manifest = select_candidate(ext_name, candidates, yes)?;
    let scope = manifest.scope;

    let mut manifest_val = None;
    if let Some(pm) = plugin_manager {
        let v = pm
            .lua
            .to_value(&manifest)
            .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
        pm.trigger_hook("on_pre_extension_remove", Some(&v.clone()))?;
        manifest_val = Some(v);
    }

    if manifest.package_type != types::PackageType::Extension {
        return Err(anyhow!("'{ext_name}' is not an extension package."));
    }

    let installed_source_path = local::get_package_source_path(&manifest)?;
    let pkg = if installed_source_path.exists() {
        let path = installed_source_path.to_str().ok_or_else(|| {
            anyhow!("Stored package source path contains invalid UTF-8")
        })?;
        zoi_lua::parser::parse_lua_package(
            path,
            Some(&manifest.version),
            Some(manifest.scope),
            true
        )?
    } else {
        let source = local::installed_manifest_source(&manifest);
        let (pkg, _, _, _, _, _, _) = resolve::resolve_package_and_version(
            &source,
            Some(manifest.scope),
            true,
            yes
        )?;
        pkg
    };

    let extension_state = read_extension_state(&manifest)?;
    let extension_info = extension_state
        .as_ref()
        .and_then(|state| state.installed_extension.clone())
        .or(pkg.extension);

    if let Some(extension_info) = extension_info {
        if extension_info.extension_type != "zoi" {
            return Err(anyhow!(
                "Unsupported extension type: {}",
                extension_info.extension_type
            ));
        }

        println!("Reverting extension changes...");
        for change in extension_info.changes.iter().rev() {
            match change {
                types::ExtensionChange::RepoGit { add } => {
                    let repo_name = get_repo_name_from_url(add);
                    if !repo_name.is_empty() {
                        println!("Removing git repository: {repo_name}");
                        if let Err(e) = revert_extension_change(
                            change,
                            extension_state.as_ref()
                        ) {
                            eprintln!(
                                "Warning: failed to remove git repo \
                                 '{repo_name}': {e}"
                            );
                        }
                    }
                }
                types::ExtensionChange::RegistryRepo { add: _ } => {
                    println!("Restoring previous default registry");
                    if let Err(e) = revert_extension_change(
                        change,
                        extension_state.as_ref()
                    ) {
                        eprintln!(
                            "Warning: failed to restore default registry: {e}"
                        );
                    }
                }
                types::ExtensionChange::RegistryAdd { add } => {
                    println!("Removing registry: {add}");
                    if let Err(e) = revert_extension_change(
                        change,
                        extension_state.as_ref()
                    ) {
                        eprintln!(
                            "Warning: failed to remove registry '{add}': {e}"
                        );
                    }
                }
                types::ExtensionChange::RepoAdd { add } => {
                    println!("Removing repository: {add}");
                    if let Err(e) = revert_extension_change(
                        change,
                        extension_state.as_ref()
                    ) {
                        eprintln!(
                            "Warning: failed to remove repo '{add}': {e}"
                        );
                    }
                }
                types::ExtensionChange::Project { add: _ } => {
                    let project_file_path =
                        get_project_file_path(extension_state.as_ref());
                    println!("Removing {}...", project_file_path.display());
                    if let Err(e) = revert_extension_change(
                        change,
                        extension_state.as_ref()
                    ) {
                        eprintln!(
                            "Warning: failed to remove '{}': {e}",
                            project_file_path.display()
                        );
                    }
                }
                types::ExtensionChange::Pgp { name, key: _ } => {
                    println!("Removing PGP key: {name}");
                    if let Err(e) = revert_extension_change(
                        change,
                        extension_state.as_ref()
                    ) {
                        eprintln!(
                            "Warning: failed to remove PGP key '{name}': {e}"
                        );
                    }
                }
                types::ExtensionChange::Plugin { name, script: _ } => {
                    println!("Removing plugin: {name}");
                    if let Err(e) = revert_extension_change(
                        change,
                        extension_state.as_ref()
                    ) {
                        eprintln!(
                            "Warning: failed to remove plugin '{name}': {e}"
                        );
                    }
                }
                types::ExtensionChange::Hook { name, content: _ } => {
                    println!("Removing global hook: {name}");
                    if let Err(e) = revert_extension_change(
                        change,
                        extension_state.as_ref()
                    ) {
                        eprintln!(
                            "Warning: failed to remove global hook '{name}': \
                             {e}"
                        );
                    }
                }
            }
        }
    } else {
        return Err(anyhow!(
            "'{ext_name}' is an extension package but contains no extension \
             data."
        ));
    }

    let package_dir = local::get_package_dir(
        scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )?;

    if package_dir.exists() {
        fs::remove_dir_all(&package_dir)?;
    }

    if let (Some(pm), Some(v)) = (plugin_manager, manifest_val) {
        pm.trigger_hook_nonfatal("on_post_extension_remove", Some(&v));
    }

    println!("Successfully removed extension '{ext_name}'.");

    Ok(())
}

/// Prompts the user to select one extension if multiple candidates match the
/// request.
fn select_candidate(
    package_name: &str,
    candidates: Vec<types::InstallManifest>,
    yes: bool
) -> Result<types::InstallManifest> {
    use colored::Colorize;
    use comfy_table::Table;
    use comfy_table::presets::UTF8_FULL;
    use dialoguer::Select;
    use dialoguer::theme::ColorfulTheme;

    if candidates.is_empty() {
        return Err(anyhow!("Package '{package_name}' is not installed."));
    }
    if candidates.len() == 1 {
        return Ok(candidates
            .into_iter()
            .next()
            .expect("Already checked length"));
    }
    if yes {
        return Err(anyhow!(
            "Package '{package_name}' matches multiple installed packages. \
             Use an explicit source like '#handle@repo/name[:sub]@version'."
        ));
    }

    let displays: Vec<_> = candidates
        .iter()
        .map(|m| {
            let source = local::installed_manifest_source(m);
            let scope_label = match m.scope {
                types::Scope::User => "user",
                types::Scope::System => "system",
                types::Scope::Project => "project"
            };
            format!("{} ({}, v{})", source, scope_label, m.version)
        })
        .collect();

    let mut table = Table::new();
    table.load_style(UTF8_FULL);
    table.set_header(vec!["#", "Source", "Version"]);
    for (i, m) in candidates.iter().enumerate() {
        table.add_row(vec![
            (i + 1).to_string(),
            local::installed_manifest_source(m),
            m.version.clone(),
        ]);
    }
    println!(
        "Found multiple installed packages matching '{}'. Please choose one:",
        package_name.cyan()
    );
    println!("{table}");

    let selection = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("Select an installed package")
        .items(&displays)
        .default(0)
        .interact()?;

    Ok(candidates
        .get(selection)
        .cloned()
        .expect("Invalid selection"))
}
