//! Helper functions for package installation and uninstallation,
//! including elevated operations and validation.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use mlua::{Function, Lua, Table};
use sha2::{Digest, Sha256, Sha512};

use crate::pkg::install::manifest;
use crate::pkg::install::resolver::InstallNode;
use crate::pkg::{local, types};

/// Reads an internal input file after confining it to the system temp
/// directory.
fn read_temp_input(path: &Path) -> Result<String> {
    let temp_root = std::env::temp_dir();
    if !crate::pkg::utils::is_safe_path(&temp_root, path) {
        return Err(anyhow!(
            "Temporary input path is outside the temp directory."
        ));
    }
    let root = temp_root.canonicalize()?;
    let resolved = path.canonicalize()?;
    if !resolved.starts_with(root) {
        return Err(anyhow!(
            "Temporary input path is outside the temp directory."
        ));
    }
    Ok(std::fs::read_to_string(resolved)?)
}

/// Installs a package with elevated privileges.
///
/// # Errors
///
/// Returns an error if the node JSON file cannot be read, if the node JSON is
/// invalid, or if the installation process fails.
pub fn elevate_install_node(
    cmd: &crate::cmd::helper::ElevateInstallNodeCommand
) -> Result<()> {
    let content = read_temp_input(&cmd.node_json)?;
    let node: InstallNode = serde_json::from_str(&content)?;

    let pkg = &node.pkg;
    let handle = &node.registry_handle;
    let sub_packages_vec = node.sub_package.clone().map(|s| vec![s]);

    // The build being replaced, read before its manifest is: what it
    // installed and the new build does not is removed afterwards.
    let previous_manifest = if pkg.install_private {
        None
    } else {
        local::is_package_installed(
            &pkg.name,
            Some(&pkg.repo),
            node.sub_package.as_deref(),
            pkg.scope
        )
        .ok()
        .flatten()
    };

    // A ZoiOS-only library the host lacks: only its shared libraries, in the
    // private library directory.
    let (installed_files, file_digests) = if pkg.install_private {
        crate::pkg::install::private_lib::install(&cmd.archive, &node)?
    } else {
        crate::pkg::install::pkg_install::run(
            &cmd.archive,
            Some(pkg.scope),
            handle,
            Some(&node.version),
            cmd.yes,
            sub_packages_vec,
            cmd.link_bins,
            None
        )?
    };

    // Same linking as the non-elevated install path: record the display
    // parent (never the "unknown" placeholder), then link this package as a
    // dependent of every installed dependency it declares.
    if let types::InstallReason::Dependency { ref parent } = node.reason
        && parent != "unknown"
    {
        let package_dir =
            local::get_package_dir(pkg.scope, handle, &pkg.repo, &pkg.name)?;
        local::add_dependent(&package_dir, parent)?;
    }
    crate::pkg::install::installer::link_dependents(&node)?;

    let manifest = manifest::create_manifest(
        pkg,
        node.reason.clone(),
        node.dependencies.clone(),
        Some(cmd.install_method.clone()),
        installed_files,
        handle,
        node.repo_type.clone(),
        &node.chosen_options,
        &node.chosen_optionals,
        node.sub_package.clone(),
        file_digests
    )?;

    local::write_manifest(&manifest)?;
    local::persist_package_source(&manifest, Path::new(&node.source))?;
    crate::pkg::install::stale_files::remove_dropped_after_install(
        previous_manifest.as_ref(),
        &manifest,
        false
    );

    Ok(())
}

/// Sets up an installed package's services with elevated privileges.
///
/// # Errors
///
/// Returns an error if the manifest JSON cannot be read or parsed, or if
/// a service cannot be set up.
pub fn activate_services(
    cmd: &crate::cmd::helper::ActivateServicesCommand
) -> Result<()> {
    let content = read_temp_input(&cmd.manifest_json)?;
    let manifest: types::InstallManifest = serde_json::from_str(&content)?;
    zoi_core::service::activate(&manifest, cmd.fresh)
}

/// Uninstalls a package with elevated privileges.
///
/// # Errors
///
/// Returns an error if the manifest JSON file cannot be read, if the manifest
/// JSON is invalid, or if the uninstallation process fails.
pub fn elevate_uninstall(
    cmd: &crate::cmd::helper::ElevateUninstallCommand
) -> Result<()> {
    let content = read_temp_input(&cmd.manifest_json)?;
    let manifest: types::InstallManifest = serde_json::from_str(&content)?;

    let handle = &manifest.registry_handle;
    let scope = manifest.scope;
    let package_dir =
        local::get_package_dir(scope, handle, &manifest.repo, &manifest.name)?;
    let version_dir = package_dir.join(manifest.store_version());

    let pkg_lua_path = local::get_package_source_path(&manifest)?;
    let mut pkg_opt = None;
    if pkg_lua_path.exists() {
        let path_str = pkg_lua_path
            .to_str()
            .ok_or_else(|| anyhow!("Package path contains invalid UTF-8"))?;
        if let Ok(p) = crate::pkg::lua::parser::parse_lua_package(
            path_str,
            Some(&manifest.version),
            Some(manifest.scope),
            true
        ) {
            pkg_opt = Some(p);
        }
    }

    crate::pkg::uninstall::deactivate_services(&manifest, &version_dir);

    if let Some(pkg) = &pkg_opt
        && let Some(hooks) = &pkg.hooks
    {
        let _ = crate::pkg::hooks::run_hooks(
            hooks,
            crate::pkg::hooks::HookType::PreRemove,
            manifest.scope
        );
    }

    if pkg_lua_path.exists() {
        let lua = Lua::new();
        // Give the uninstall script a throwaway working directory so `cmd`
        // and other build-time APIs work; it is removed afterwards.
        let work_dir = tempfile::Builder::new()
            .prefix("zoi-uninstall-")
            .tempdir()?;
        let work_dir_str = work_dir.path().to_string_lossy().to_string();
        if crate::pkg::lua::functions::setup_lua_environment(
            &lua,
            &crate::pkg::utils::get_platform()?,
            Some(&manifest.version),
            pkg_lua_path.to_str(),
            None,
            Some(&work_dir_str),
            None,
            manifest.sub_package.as_deref(),
            Some(manifest.scope),
            None,
            true
        )
        .is_ok()
        {
            let lua_code = crate::pkg::utils::read_file_within(
                &version_dir,
                &pkg_lua_path
            )?;
            if lua.load(&lua_code).exec().is_ok() {
                if let Ok(uninstall_fn) =
                    lua.globals().get::<Function>("uninstall")
                {
                    let _ = uninstall_fn.call::<()>(());
                }

                if let Ok(uninstall_ops) =
                    lua.globals().get::<Table>("__ZoiUninstallOperations")
                {
                    for op in uninstall_ops.sequence_values::<Table>() {
                        if let Ok(op) = op
                            && let Ok(op_type) = op.get::<String>("op")
                            && op_type == "zrm"
                        {
                            let path_to_remove: String =
                                op.get("path").unwrap_or_default();
                            let path = std::path::PathBuf::from(
                                crate::pkg::utils::expand_placeholders(
                                    &path_to_remove,
                                    &version_dir,
                                    scope
                                )?
                            );
                            if path.exists() {
                                if path.is_dir() {
                                    let _ = std::fs::remove_dir_all(path);
                                } else {
                                    let _ = std::fs::remove_file(path);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(bins) = &manifest.bins {
        let bin_root = crate::pkg::utils::get_system_bin_dir();

        for bin in bins {
            let symlink_path = bin_root.join(bin);
            if symlink_path.is_symlink() || symlink_path.exists() {
                let _ = std::fs::remove_file(&symlink_path);
            }
        }
    }

    for file_path_str in &manifest.installed_files {
        // Manifest entries use placeholders such as ${usrroot}, so they must
        // be expanded before any filesystem lookup.
        let expanded = crate::pkg::utils::expand_placeholders(
            file_path_str,
            &version_dir,
            scope
        )?;
        let file_path = PathBuf::from(expanded);
        // Use symlink_metadata so links are removed even when they dangle
        // or point to a directory; only the link is deleted.
        let Ok(meta) = std::fs::symlink_metadata(&file_path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            let _ = std::fs::remove_file(&file_path);
        } else if meta.is_dir() {
            // Only remove if empty to be safe: a populated directory may
            // contain files that no longer belong to this package.
            if std::fs::read_dir(&file_path)
                .is_ok_and(|mut entries| entries.next().is_none())
            {
                let _ = std::fs::remove_dir(&file_path);
            }
        } else {
            let _ = std::fs::remove_file(&file_path);
        }
    }

    let manifest_path = version_dir
        .join(local::manifest_filename(manifest.sub_package.as_deref()));
    if manifest_path.exists() {
        std::fs::remove_file(&manifest_path)?;
    }
    // Remove the legacy YAML twin if an old install left one behind.
    let legacy_path = version_dir.join(format!(
        "manifest{}.yaml",
        manifest
            .sub_package
            .as_deref()
            .map_or_else(String::new, |sub| format!("-{sub}"))
    ));
    if legacy_path != manifest_path && legacy_path.exists() {
        std::fs::remove_file(legacy_path)?;
    }

    if version_dir.exists() && std::fs::read_dir(&version_dir)?.next().is_none()
    {
        std::fs::remove_dir_all(version_dir)?;
    }

    if let Ok(mut entries) = std::fs::read_dir(&package_dir)
        && entries.next().is_none()
    {
        std::fs::remove_dir_all(package_dir)?;
    }

    let parent_id = format!(
        "#{}@{}/{}@{}",
        manifest.registry_handle,
        manifest.repo,
        manifest.name,
        manifest.version
    );
    for dep_str in &manifest.installed_dependencies {
        if let Ok(dep) =
            crate::pkg::dependencies::parse_dependency_string(dep_str)
            && dep.manager == "zoi"
        {
            let dep_req =
                crate::pkg::resolve::parse_source_string(dep.package)?;
            let dep_matches =
                crate::pkg::local::find_installed_manifests_matching(
                    &dep_req, scope
                )?;
            if dep_matches.len() == 1
                && let Some(dep_manifest) = dep_matches.first()
                && let Ok(dep_pkg_dir) = crate::pkg::local::get_package_dir(
                    dep_manifest.scope,
                    &dep_manifest.registry_handle,
                    &dep_manifest.repo,
                    &dep_manifest.name
                )
            {
                let _ = crate::pkg::local::remove_dependent(
                    &dep_pkg_dir,
                    &parent_id
                );
            }
        }
    }

    if let Some(pkg) = &pkg_opt
        && let Some(hooks) = &pkg.hooks
    {
        let _ = crate::pkg::hooks::run_hooks(
            hooks,
            crate::pkg::hooks::HookType::PostRemove,
            manifest.scope
        );
    }

    Ok(())
}

/// Supported hash types for file verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashType {
    /// SHA-512 hash.
    Sha512,
    /// SHA-256 hash.
    Sha256
}

/// Updates a digest from a reader.
fn update_digest_from_reader<R: Read, D: Digest>(
    reader: &mut R,
    hasher: &mut D
) -> Result<()> {
    let mut buffer = [0; 8192];
    loop {
        let bytes_read = reader.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        if let Some(chunk) = buffer.get(..bytes_read) {
            hasher.update(chunk);
        }
    }
    Ok(())
}

/// Calculates the hash of a file or remote URL.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or read, or if the remote URL
/// cannot be downloaded.
pub fn get_hash(source: &str, hash_type: HashType) -> Result<String> {
    let mut hasher_sha512 = Sha512::new();
    let mut hasher_sha256 = Sha256::new();

    if source.starts_with("http://") || source.starts_with("https://") {
        let client = crate::pkg::utils::get_http_client()?;
        let mut response = client.get(source).send()?;
        if !response.status().is_success() {
            let status = response.status();
            return Err(anyhow!("Failed to download file from URL: {status}"));
        }
        match hash_type {
            HashType::Sha512 => {
                update_digest_from_reader(&mut response, &mut hasher_sha512)?;
            }
            HashType::Sha256 => {
                update_digest_from_reader(&mut response, &mut hasher_sha256)?;
            }
        }
    } else {
        let mut file = File::open(source)?;
        match hash_type {
            HashType::Sha512 => {
                update_digest_from_reader(&mut file, &mut hasher_sha512)?;
            }
            HashType::Sha256 => {
                update_digest_from_reader(&mut file, &mut hasher_sha256)?;
            }
        }
    }

    let hash = match hash_type {
        HashType::Sha512 => hex::encode(hasher_sha512.finalize()),
        HashType::Sha256 => hex::encode(hasher_sha256.finalize())
    };

    Ok(hash)
}

/// Validation utilities for Zoi specification files.
pub mod validate {
    use std::path::Path;

    use anyhow::{Result, anyhow};
    use colored::Colorize;

    /// Validates a Zoi specification file (e.g. repo.yaml, a built-in
    /// `<registry>.yaml`, advisories.json, packages.json).
    ///
    /// # Errors
    ///
    /// Returns an error if the file does not exist, cannot be read, or if the
    /// file content does not match any known Zoi specification.
    pub fn run(file: &Path) -> Result<()> {
        if !file.exists() {
            let path = file.display();
            return Err(anyhow!("File does not exist: {path}"));
        }

        let content = std::fs::read_to_string(file)?;
        let file_name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();

        let path = file.display();
        println!("{} Validating {path}...", "::".bold().blue());

        if file_name == "repo.yaml" || file_name == "repo.yml" {
            let _: crate::pkg::types::RepoConfig =
                serde_yaml::from_str(&content)
                    .map_err(|e| anyhow!("Invalid repo.yaml spec: {e}"))?;
            println!("{} file is a valid repo.yaml spec.", "OK".bold().green());
        } else if file_name == "advisories.json" {
            let _: crate::pkg::types::AdvisoryRegistry =
                serde_json::from_str(&content).map_err(|e| {
                    anyhow!("Invalid advisories.json spec: {e}")
                })?;
            println!(
                "{} file is a valid advisories.json spec.",
                "OK".bold().green()
            );
        } else if file_name == "packages.json" {
            let _: crate::pkg::purl::RegistryIndex =
                serde_json::from_str(&content)
                    .map_err(|e| anyhow!("Invalid packages.json spec: {e}"))?;
            println!(
                "{} file is a valid packages.json spec.",
                "OK".bold().green()
            );
        } else if file_name.ends_with(".sec.yaml")
            || file_name.ends_with(".sec.yml")
        {
            let _: crate::pkg::types::Advisory = serde_yaml::from_str(&content)
                .map_err(|e| {
                    anyhow!("Invalid security advisory (.sec.yaml) spec: {e}")
                })?;
            println!("{} file is a valid .sec.yaml spec.", "OK".bold().green());
        } else if file_name.ends_with(".hook.yaml")
            || file_name.ends_with(".hook.yml")
        {
            let _: crate::pkg::hooks::global::GlobalHook =
                serde_yaml::from_str(&content).map_err(|e| {
                    anyhow!("Invalid global hook (.hook.yaml) spec: {e}")
                })?;
            println!(
                "{} file is a valid .hook.yaml spec.",
                "OK".bold().green()
            );
        } else if file.extension().and_then(|e| e.to_str()) == Some("json") {
            if serde_json::from_str::<crate::pkg::types::AdvisoryRegistry>(
                &content
            )
            .is_ok()
            {
                println!(
                    "{} file matches advisories.json spec.",
                    "OK".bold().green()
                );
            } else if serde_json::from_str::<crate::pkg::purl::RegistryIndex>(
                &content
            )
            .is_ok()
            {
                println!(
                    "{} file matches packages.json spec.",
                    "OK".bold().green()
                );
            } else {
                return Err(anyhow!(
                    "File does not match any known Zoi JSON spec \
                     (advisories.json, or packages.json)"
                ));
            }
        } else if file.extension().and_then(|e| e.to_str()) == Some("yaml")
            || file.extension().and_then(|e| e.to_str()) == Some("yml")
        {
            if serde_yaml::from_str::<crate::pkg::types::RepoConfig>(&content)
                .is_ok()
            {
                println!(
                    "{} file matches repo.yaml spec.",
                    "OK".bold().green()
                );
            } else if serde_yaml::from_str::<crate::pkg::types::Advisory>(
                &content
            )
            .is_ok()
            {
                println!(
                    "{} file matches .sec.yaml spec.",
                    "OK".bold().green()
                );
            } else if serde_yaml::from_str::<crate::pkg::types::BuiltinRegistry>(
                &content
            )
            .is_ok()
            {
                println!(
                    "{} file matches a built-in registry YAML spec.",
                    "OK".bold().green()
                );
            } else {
                return Err(anyhow!(
                    "File does not match any known Zoi YAML spec (repo.yaml \
                     or .sec.yaml)"
                ));
            }
        } else {
            return Err(anyhow!(
                "Unsupported file extension. Please provide a .json or .yaml \
                 file"
            ));
        }

        Ok(())
    }
}
