//! Helper functions for package installation and uninstallation,
//! including elevated operations and validation.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow};
use sha2::{Digest, Sha256, Sha512};

use crate::pkg::install::pkg_install::Placed;
use crate::pkg::install::resolver::InstallNode;
use crate::pkg::install::{manifest, split};
use crate::pkg::uninstall::Removal;
use crate::pkg::{local, types};

/// The user who started this process through sudo or doas.
#[cfg(unix)]
pub(crate) fn invoking_uid() -> Option<u32> {
    if let Ok(uid) = std::env::var("SUDO_UID") {
        return uid.parse().ok();
    }
    let user = std::env::var("DOAS_USER").ok()?;
    nix::unistd::User::from_name(&user)
        .ok()
        .flatten()
        .map(|user| user.uid.as_raw())
}

/// Reads an internal input file the caller of this helper wrote.
///
/// The file itself is checked rather than where it is: the caller's temp
/// directory is often not this process's (sudo drops `TMPDIR`, and macOS
/// has one per user).
///
/// # Errors
///
/// Returns an error if the file cannot be read, is a link or not a regular
/// file, belongs to someone other than root, this user or the one who
/// started the helper, or can be written by others.
pub fn read_temp_input(path: &Path) -> Result<String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Refuses a link, and does not wait for the writer of a FIFO.
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(|e| {
        anyhow!("Could not open the helper input '{}': {e}", path.display())
    })?;
    // Of the opened file, so it cannot be swapped after the checks.
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(anyhow!(
            "The helper input '{}' is not a regular file.",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let owner = meta.uid();
        let trusted = owner == 0
            || owner == nix::unistd::geteuid().as_raw()
            || Some(owner) == invoking_uid();
        if !trusted || meta.mode() & 0o022 != 0 {
            return Err(anyhow!(
                "The helper input '{}' can be changed by other users.",
                path.display()
            ));
        }
    }
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    Ok(content)
}

/// Runs `zoi helper <subcommand> --input-json <file>` as root through
/// sudo or doas, with `input` serialized into the file, in the same root as
/// this process.
///
/// # Errors
///
/// Returns an error if no escalator is found, the input cannot be written,
/// or the helper fails (it printed why).
pub fn run_helper_as_root(
    subcommand: &str,
    input: &impl serde::Serialize
) -> Result<()> {
    run_with_input(zoi_core::process::root_helper(subcommand)?, input)
        .with_context(|| format!("zoi helper {subcommand}"))
}

/// Runs `cmd`, a `zoi helper` that takes `--input-json`, with `input`
/// serialized into that file.
///
/// # Errors
///
/// Returns an error if the input cannot be written, or the helper fails (it
/// printed why).
pub fn run_with_input(
    mut cmd: std::process::Command,
    input: &impl serde::Serialize
) -> Result<()> {
    use std::io::Write as _;
    let mut temp_file = tempfile::NamedTempFile::new()?;
    temp_file.write_all(serde_json::to_string(input)?.as_bytes())?;
    cmd.arg("--input-json").arg(temp_file.path());
    if zoi_core::process::helper_succeeded(zoi_core::screen::status(&mut cmd)?)
    {
        Ok(())
    } else {
        Err(anyhow!("it failed (see above)"))
    }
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
    if cmd.condensed {
        zoi_core::screen::stand_below();
    }
    let content = read_temp_input(&cmd.node_json)?;
    let node: InstallNode = serde_json::from_str(&content)?;

    if let Some(claimed) = &cmd.claimed_json {
        let files: Vec<std::path::PathBuf> =
            serde_json::from_str(&read_temp_input(claimed)?)?;
        crate::pkg::install::stale_files::claim_files(
            "the caller's transaction".to_string(),
            files.iter().map(std::path::PathBuf::as_path)
        );
    }

    if let Some(whole) = &cmd.whole_json {
        let whole: types::InstallManifest =
            serde_json::from_str(&read_temp_input(whole)?)?;
        split::remember(&whole, &node.store_version());
    }

    if cmd.verbose {
        zoi_core::screen::show_details();
    }
    // The caller's live line comes back when this is over.
    let step = cmd.condensed.then(zoi_core::screen::Step::unseen);
    let step = step.as_ref();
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
        .or_else(|| split::whole_before_node(&node))
    };
    let put_back = !pkg.install_private
        && node.sub_package.is_none()
        && !split::pieces_before(pkg, handle).is_empty();

    // Install hooks run here, as root, on a first install (the unprivileged
    // parent leaves them to this helper).
    let label = node
        .sub_package
        .as_ref()
        .map_or_else(|| pkg.name.clone(), |sub| format!("{}:{sub}", pkg.name));
    let hooks = pkg.hooks.as_ref().filter(|_| {
        crate::pkg::install::installer::runs_install_hooks(
            pkg,
            previous_manifest.is_some() || put_back
        )
    });
    if let Some(hooks) = hooks {
        crate::pkg::hooks::run_hooks_for(
            hooks,
            crate::pkg::hooks::HookType::PreInstall,
            pkg.scope,
            &label,
            step
        )?;
    }

    // A ZoiOS-only library the host lacks: only its shared libraries, in the
    // private library directory.
    let Placed {
        files: installed_files,
        digests: file_digests,
        size,
        attributes,
        mut journal
    } = if pkg.install_private {
        crate::pkg::install::private_lib::install(&cmd.archive, &node)?
    } else {
        if cmd.files_checked {
            crate::pkg::install::file_conflicts::settle(&cmd.archive);
        }
        crate::pkg::install::pkg_install::place(
            &cmd.archive,
            Some(pkg),
            Some(pkg.scope),
            handle,
            Some(&node.version),
            cmd.yes,
            sub_packages_vec,
            cmd.link_bins,
            step
        )?
    };

    let mut manifest = manifest::create_manifest(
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

    manifest.recommended.clone_from(&node.recommended);
    manifest.installed_size = Some(size);
    types::InstalledArchive {
        digest: cmd.archive_digest.clone(),
        signers: cmd.signers.clone()
    }
    .record_in(&mut manifest);
    manifest.attributes = (!manifest.installed_files.is_empty()
        || !attributes.dirs.is_empty())
    .then_some(attributes);
    local::write_manifest(&manifest)?;
    crate::pkg::install::installer::persist_package_source(
        &manifest,
        Path::new(&node.source)
    )?;
    // Until here an error, a crash or a power loss undoes the install.
    journal.commit();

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

    split::disown_whole(&node.pkg, &manifest);
    crate::pkg::install::stale_files::remove_dropped_after_install(
        split::to_clear(&node, previous_manifest.as_ref()).as_deref(),
        &manifest,
        false
    );
    // The caller records the package in its own database. Later installs of
    // system packages ask root's which package owns a file, so it has to be
    // there too.
    if let Err(e) = crate::pkg::db::open_connection("local").and_then(|conn| {
        crate::pkg::db::record_installed_package(
            &conn,
            pkg,
            handle,
            pkg.scope,
            node.sub_package.as_deref(),
            &node.reason,
            &manifest.installed_files
        )
    }) {
        eprintln!(
            "Warning: could not record the files of '{label}' in the system \
             database: {e}"
        );
    }

    if let Some(hooks) = hooks {
        crate::pkg::hooks::run_hooks_for(
            hooks,
            crate::pkg::hooks::HookType::PostInstall,
            pkg.scope,
            &label,
            step
        )?;
    }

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
    let before = match &cmd.before_json {
        Some(path) => serde_json::from_str(&read_temp_input(path)?)?,
        None => zoi_install::service::Before::default()
    };
    zoi_install::service::activate(&manifest, &before, cmd.fresh)
}

/// Uninstalls a package with elevated privileges: the same removal as an
/// unprivileged uninstall (`zoi_uninstall::remove_installed`), run as root.
/// The caller records the result in its database and lockfile.
///
/// # Errors
///
/// Returns an error if the manifest JSON file cannot be read, if the manifest
/// JSON is invalid or of another scope than the system's, or if the
/// uninstallation process fails.
pub fn elevate_uninstall(
    cmd: &crate::cmd::helper::ElevateUninstallCommand
) -> Result<()> {
    if cmd.condensed {
        zoi_core::screen::condense();
        zoi_core::screen::stand_below();
    }
    let content = read_temp_input(&cmd.manifest_json)?;
    let manifest: types::InstallManifest = serde_json::from_str(&content)?;
    crate::cmd::update::check_system_scope([&manifest])?;
    crate::pkg::uninstall::remove_installed(
        &manifest,
        cmd.activate.as_deref(),
        if cmd.replaced {
            Removal::Replaced
        } else {
            Removal::Uninstall
        },
        cmd.yes,
        cmd.quiet
    )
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

    /// Validates a Zoi specification file (e.g. a `.pkg.lua` recipe,
    /// repo.yaml, a built-in `<registry>.yaml`, advisories.json,
    /// packages.json).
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
            let config: crate::pkg::types::RepoConfig =
                serde_yaml::from_str(&content)
                    .map_err(|e| anyhow!("Invalid repo.yaml spec: {e}"))?;
            check_repo_config(&config)?;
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
            let advisory: crate::pkg::types::Advisory =
                serde_yaml::from_str(&content).map_err(|e| {
                    anyhow!("Invalid security advisory (.sec.yaml) spec: {e}")
                })?;
            crate::pkg::registry::validate_advisory(&advisory).map_err(
                |e| anyhow!("Invalid security advisory (.sec.yaml) spec: {e}")
            )?;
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
        } else if file_name.ends_with(".pkg.lua") {
            // A recipe is checked by evaluating it as `zoi install` would:
            // its Lua must run and its metadata must be a valid package.
            let path_str = file.to_str().ok_or_else(|| {
                anyhow!("Path is not valid UTF-8: {}", file.display())
            })?;
            let pkg = crate::pkg::lua::parser::parse_lua_package(
                path_str, None, None, true
            )
            .map_err(|e| anyhow!("Invalid package recipe: {e:#}"))?;
            // The same checks as `zoi package doctor`, so the two agree.
            let report = crate::pkg::package::doctor::run(file, None, None)?;
            for warning in &report.warnings {
                println!("{} {warning}", "Warning:".yellow().bold());
            }
            if !report.errors.is_empty() {
                return Err(anyhow!(
                    "Invalid package recipe ({} error{}):\n  {}",
                    report.errors.len(),
                    if report.errors.len() == 1 { "" } else { "s" },
                    report.errors.join("\n  ")
                ));
            }
            println!(
                "{} file is a valid package recipe ({}@{}).",
                "OK".bold().green(),
                pkg.name,
                pkg.version.as_deref().unwrap_or("?")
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
            if let Ok(config) =
                serde_yaml::from_str::<crate::pkg::types::RepoConfig>(&content)
            {
                check_repo_config(&config)?;
                println!(
                    "{} file matches repo.yaml spec.",
                    "OK".bold().green()
                );
            } else if let Ok(advisory) =
                serde_yaml::from_str::<crate::pkg::types::Advisory>(&content)
            {
                crate::pkg::registry::validate_advisory(&advisory).map_err(
                    |e| anyhow!("Invalid security advisory spec: {e}")
                )?;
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
                    "File does not match any known Zoi YAML spec (repo.yaml, \
                     a .sec.yaml advisory, a .hook.yaml global hook, or a \
                     built-in registry YAML). Name a .sec.yaml or .hook.yaml \
                     file so, to have it checked as one."
                ));
            }
        } else {
            return Err(anyhow!(
                "Unsupported file extension. Please provide a .pkg.lua, .json \
                 or .yaml file"
            ));
        }

        Ok(())
    }

    /// Checks what the `repo.yaml` schema alone does not: that the
    /// registry's handle (`#handle@repo/package`), its `handle` or else its
    /// `name`, can be one.
    ///
    /// # Errors
    ///
    /// Returns an error if it is not a valid registry handle.
    fn check_repo_config(config: &crate::pkg::types::RepoConfig) -> Result<()> {
        zoi_core::utils::validate_registry_handle(config.handle()).map_err(
            |e| anyhow!("Invalid repo.yaml: the registry's handle: {e}")
        )
    }
}
