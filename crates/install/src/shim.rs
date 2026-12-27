use std::path::PathBuf;
use std::{env, fs};

use anyhow::{Result, anyhow};
use walkdir::WalkDir;
use zoi_core::config;
use zoi_core::types::Scope;
use zoi_core::utils::{ask_for_confirmation, symlink_file};
use zoi_db as db;
use zoi_plugins::PluginManager;
use zoi_project as project;
use zoi_resolver::{local, resolve};
#[cfg(target_os = "linux")]
use zoi_sandbox as sandbox;

/// Runs a binary through the Zoi shim mechanism.
///
/// # Errors
///
/// Returns an error if the binary cannot be resolved, if sandboxing fails,
/// or if execution of the binary fails.
pub fn run_shim(
    bin_name: &str,
    args: Vec<std::ffi::OsString>,
    plugin_manager: Option<&PluginManager>,
    auto_install: Option<&dyn Fn(&str, &str) -> Result<()>>
) -> Result<()> {
    let bin_path =
        resolve_to_installed_bin(bin_name, plugin_manager, auto_install)?;

    #[cfg(target_os = "linux")]
    {
        if let Some((m, version_dir)) = owning_manifest(&bin_path)
            && let Some(sandbox) = m.sandbox
            && sandbox.enabled
        {
            use std::os::unix::process::CommandExt;
            let mut cmd =
                sandbox::wrap_command(&bin_path, &[], &sandbox, &version_dir)?;
            // The program comes last, so these are its arguments.
            cmd.args(args);
            let err = cmd.exec();
            return Err(anyhow!(
                "Failed to execute sandboxed binary '{bin_name}': {err}"
            ));
        }
    }

    let mut cmd = std::process::Command::new(bin_path);
    cmd.args(args);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        Err(anyhow!("Failed to execute binary '{bin_name}': {err}"))
    }

    #[cfg(windows)]
    {
        let mut child = cmd.spawn()?;
        let status = child.wait()?;
        std::process::exit(status.code().unwrap_or(0));
    }
}

/// Finds the install manifest of the package that ships `bin_path`: the
/// nearest directory above it holding store manifests (`manifest.json`,
/// `manifest-<sub>.json`, or a legacy YAML one) is its version directory.
/// Of a split package's manifests there, the one listing the program wins.
///
/// Returns the manifest and its version directory.
#[cfg(target_os = "linux")]
fn owning_manifest(
    bin_path: &std::path::Path
) -> Option<(zoi_core::types::InstallManifest, PathBuf)> {
    let mut current = bin_path.parent();
    while let Some(dir) = current {
        let mut manifests: Vec<zoi_core::types::InstallManifest> =
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| {
                    let name = entry.file_name().to_string_lossy().to_string();
                    name.starts_with("manifest")
                        && std::path::Path::new(&name).extension().is_some_and(
                            |ext| {
                                ext.eq_ignore_ascii_case("json")
                                    || ext.eq_ignore_ascii_case("yaml")
                            }
                        )
                })
                .filter_map(|entry| {
                    local::read_store_manifest(&entry.path()).ok()
                })
                .collect();
        if !manifests.is_empty() {
            let rel = bin_path
                .strip_prefix(dir)
                .map(|r| {
                    let r = zoi_core::utils::with_forward_slashes(
                        &r.to_string_lossy()
                    );
                    format!("${{pkgstore}}/{r}")
                })
                .unwrap_or_default();
            let index = manifests
                .iter()
                .position(|m| m.installed_files.contains(&rel))
                .unwrap_or(0);
            return Some((manifests.swap_remove(index), dir.to_path_buf()));
        }
        current = dir.parent();
    }
    None
}

/// Resolves a binary name to its installed path in the Zoi store.
///
/// # Errors
///
/// Returns an error if the binary cannot be found in the store, if the
/// desired version cannot be determined, or if automatic installation fails.
pub fn resolve_to_installed_bin(
    bin_name: &str,
    plugin_manager: Option<&PluginManager>,
    auto_install: Option<&dyn Fn(&str, &str) -> Result<()>>
) -> Result<PathBuf> {
    let desired_version = get_desired_version(bin_name, plugin_manager)?;

    let providers = exact_bin_providers(bin_name)?;

    if let Some(version) = &desired_version {
        for provider in &providers {
            if let Some(path) =
                search_store_for_version(&provider.name, version, bin_name)?
            {
                return Ok(path);
            }
        }

        if let Some(install) = auto_install
            && ask_for_confirmation(
                &format!(
                    "Binary '{bin_name}' v{version} is required but not \
                     installed. Install it now?"
                ),
                false
            )
        {
            install(bin_name, version)?;
            let providers = exact_bin_providers(bin_name)?;
            for provider in &providers {
                if let Some(path) =
                    search_store_for_version(&provider.name, version, bin_name)?
                {
                    return Ok(path);
                }
            }
        }
    }

    if providers.is_empty() {
        return Err(anyhow!(
            "No installed package provides binary '{bin_name}'. Run 'zoi \
             provides {bin_name}' to find providers."
        ));
    }

    if let Some(version) = &desired_version {
        for provider in &providers {
            if let Some(path) =
                search_store_for_version(&provider.name, version, bin_name)?
            {
                return Ok(path);
            }
        }
    }

    let Some(provider) = providers.first() else {
        return Err(anyhow!(
            "No installed package provides binary '{bin_name}'."
        ));
    };
    let pkg_name = provider.name.as_str();

    if let Some(path) = search_store_for_version(pkg_name, "latest", bin_name)?
    {
        return Ok(path);
    }

    let version = [Scope::Project, Scope::User, Scope::System]
        .into_iter()
        .find_map(|scope| {
            local::is_package_installed(
                pkg_name,
                Some(&provider.repo),
                provider.sub_package.as_deref(),
                scope
            )
            .ok()
            .flatten()
        })
        .map(|manifest| manifest.version)
        .ok_or_else(|| {
            anyhow!("Package '{pkg_name}' has no installed manifest")
        })?;

    if let Some(path) = search_store_for_version(pkg_name, &version, bin_name)?
    {
        return Ok(path);
    }

    for scope in [Scope::Project, Scope::User, Scope::System] {
        let store_root = local::get_store_base_dir(scope)?;
        if !store_root.exists() {
            continue;
        }

        for entry in fs::read_dir(store_root)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            if let Some(dir_name) = path.file_name().and_then(|s| s.to_str())
                && dir_name.ends_with(&format!("-{pkg_name}"))
            {
                let latest_dir = path.join("latest");
                if latest_dir.exists()
                    && let Some(p) = find_bin_in_dir(&latest_dir, bin_name)
                {
                    return Ok(p);
                }
            }
        }
    }

    Err(anyhow!(
        "Could not locate binary '{bin_name}' in the Zoi store. Try \
         reinstalling the provider package."
    ))
}

/// Finds the version for a binary in a `.tool-versions` file.
///
/// asdf allows several tool/version pairs on one line
/// (`node 20.1.0 ruby 3.2.1`), so the pairs are walked rather than only the
/// first two tokens. Reading just the first pair silently ignored every tool
/// after the first on a line, so those binaries fell through to `latest`
/// instead of the pinned version.
fn find_tool_versions_version(bin_name: &str) -> Result<Option<String>> {
    find_tool_versions_version_from(bin_name, &env::current_dir()?)
}

/// Searches `start` and its parent directories for a `.tool-versions` entry for
/// `bin_name`.
///
/// Taking the starting directory as an argument keeps this free of the
/// process-wide working directory, so it can be tested without mutating global
/// state.
fn find_tool_versions_version_from(
    bin_name: &str,
    start: &std::path::Path
) -> Result<Option<String>> {
    let mut current_dir = start.to_path_buf();
    loop {
        let tool_versions_path = current_dir.join(".tool-versions");
        if tool_versions_path.exists() {
            let content = fs::read_to_string(&tool_versions_path)?;
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let parts: Vec<&str> = line.split_whitespace().collect();
                for pair in parts.chunks(2) {
                    if let (Some(tool), Some(version)) =
                        (pair.first(), pair.get(1))
                        && *tool == bin_name
                    {
                        return Ok(Some((*version).to_string()));
                    }
                }
            }
        }
        if !current_dir.pop() {
            break;
        }
    }
    Ok(None)
}

/// Gets the desired version for a binary from various sources.
fn get_desired_version(
    bin_name: &str,
    plugin_manager: Option<&PluginManager>
) -> Result<Option<String>> {
    let env_var_name =
        format!("ZOI_{}_VERSION", bin_name.to_uppercase().replace('-', "_"));
    if let Ok(v) = env::var(&env_var_name) {
        return Ok(Some(v));
    }

    if let Some(pm) = plugin_manager
        && let Ok(Some(v)) = pm.trigger_resolve_shim_version(bin_name)
    {
        return Ok(Some(v));
    }

    // The nearest zoi.lua, here or in a parent directory, as for
    // `.tool-versions`.
    if let Some(project_cfg) = env::current_dir()
        .ok()
        .and_then(|dir| project::config::find_project_root(&dir))
        .and_then(|root| project::config::load_from(&root).ok())
    {
        for pkg_spec in project_cfg.pkgs {
            if let Ok(req) = resolve::parse_source_string(&pkg_spec) {
                let is_match = req.name == bin_name || {
                    if let Ok(providers) = exact_bin_providers(bin_name) {
                        providers.iter().any(|p| p.name == req.name)
                    } else {
                        false
                    }
                };

                if is_match && let Some(v) = req.version_spec {
                    return Ok(Some(v));
                }
            }
        }
    }

    if let Ok(Some(v)) = find_tool_versions_version(bin_name) {
        return Ok(Some(v));
    }

    let cfg = config::read_config()?;
    if let Some(v) = cfg.versions.get(bin_name) {
        return Ok(Some(v.clone()));
    }

    Ok(None)
}

/// Returns the installed packages that provide exactly the binary
/// `bin_name`, across every scope (project first, matching the store search
/// order), plus rows recorded without a scope.
///
/// `db::find_provides` is the fuzzy search behind `zoi provides` (substring
/// matches on binary names, path-suffix matches on files), so a shim for
/// `go` could resolve to a package that merely ships `gofmt`. Shims need the
/// exact provider.
fn exact_bin_providers(bin_name: &str) -> Result<Vec<db::BinProvider>> {
    let conn = db::open_connection("local")?;
    let mut providers = Vec::new();
    for scope in [
        Some(Scope::Project),
        Some(Scope::User),
        Some(Scope::System),
        None
    ] {
        providers.extend(db::find_exact_bin_providers(&conn, bin_name, scope)?);
    }
    Ok(providers)
}

/// Searches the Zoi store for a specific version of a package that provides a
/// binary.
fn search_store_for_version(
    pkg_name: &str,
    version: &str,
    bin_name: &str
) -> Result<Option<PathBuf>> {
    for scope in [Scope::Project, Scope::User, Scope::System] {
        let store_root = local::get_store_base_dir(scope)?;
        if !store_root.exists() {
            continue;
        }

        for entry in fs::read_dir(store_root)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            if let Some(dir_name) = path.file_name().and_then(|s| s.to_str())
                && dir_name.ends_with(&format!("-{pkg_name}"))
            {
                let latest_dir = path.join("latest");
                if latest_dir.exists()
                    && (version == "latest" || version.is_empty())
                    && let Some(p) = find_bin_in_dir(&latest_dir, bin_name)
                {
                    return Ok(Some(p));
                }

                if version != "latest" && !version.is_empty() {
                    // The newest installed build the request accepts.
                    let mut candidates = Vec::new();
                    for v_entry in fs::read_dir(&path)? {
                        let v_entry = v_entry?;
                        let v_name =
                            v_entry.file_name().to_string_lossy().to_string();
                        if v_name != "latest"
                            && v_name != "dependents"
                            && !v_name.starts_with('.')
                            && v_entry.path().is_dir()
                            && store_version_matches(&v_name, version)
                        {
                            candidates.push(v_name);
                        }
                    }
                    candidates.sort_by(|a, b| {
                        store_full_version(b).cmp(&store_full_version(a))
                    });
                    for v_name in candidates {
                        if let Some(p) =
                            find_bin_in_dir(&path.join(&v_name), bin_name)
                        {
                            return Ok(Some(p));
                        }
                    }
                }
            }
        }
    }
    Ok(None)
}

/// The epoch, version and revision of a store directory name
/// (`[epoch_]version-revision`).
fn store_full_version(dir_name: &str) -> zoi_core::version::FullVersion<'_> {
    let (epoch, rest) = zoi_core::version::split_epoch(dir_name);
    let (version, revision) = zoi_core::version::split_revision(rest);
    zoi_core::version::FullVersion::new(epoch, version, revision.unwrap_or("1"))
}

/// Whether the store directory `dir_name` holds a build the version
/// request `spec` accepts.
///
/// `spec` is what a project pins: an exact version (`20.11.1`), a full
/// store version (`20.11.1-2`), a partial version standing for every
/// version under it (`20`, `20.11`, never `200`), or a range (`^20`,
/// `>=18 <21`, `~1.2`).
fn store_version_matches(dir_name: &str, spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() {
        return false;
    }
    if dir_name == spec {
        return true;
    }
    let full = store_full_version(dir_name);
    if full.version == spec {
        return true;
    }
    if spec.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        && !spec.ends_with('.')
    {
        return full.version.starts_with(&format!("{spec}."));
    }
    zoi_core::version::version_in_range(spec, full) == Some(true)
}

/// Finds a binary in a directory, checking `bin/` first and then walking the
/// directory.
///
/// Only executable files count: packages also ship files named after their
/// commands that are not programs, such as bash completions.
fn find_bin_in_dir(dir: &std::path::Path, bin_name: &str) -> Option<PathBuf> {
    // The program directories first: a package with a system layout in its
    // store has them under `usr`, and walking its tree would take time on
    // every start and could find a private `usr/lib/foo/foo` first.
    for programs in ["bin", "usr/bin", "usr/local/bin", "sbin", "usr/sbin"] {
        let bin_path = dir.join(programs).join(bin_name);
        if zoi_core::utils::is_executable_file(&bin_path) {
            return Some(bin_path);
        }
    }

    WalkDir::new(dir)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .find(|entry| {
            entry.file_name().to_string_lossy() == bin_name
                && zoi_core::utils::is_executable_file(entry.path())
        })
        .map(|entry| entry.path().to_path_buf())
}

/// Creates a shim at the specified path: a link to this Zoi, or to the
/// target's `/usr/bin/zoi` in a sysroot (see `utils::shim_target`).
///
/// # Errors
///
/// Returns an error if the current executable path cannot be determined
/// or if creating the symbolic link fails.
pub fn create_shim(link_path: &std::path::Path) -> Result<()> {
    let zoi_exe = zoi_core::utils::shim_target()?;
    symlink_file(&zoi_exe, link_path)
        .map_err(|e| anyhow!("Failed to create shim: {e}"))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::find_bin_in_dir;
    use super::{find_tool_versions_version_from, store_version_matches};

    /// A program in `usr/bin` is found before a file of the same name in a
    /// private directory.
    #[cfg(unix)]
    #[test]
    fn programs_are_looked_for_in_program_directories_first() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        for path in ["usr/aaa/foo", "usr/lib/foo/foo", "usr/bin/foo"] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent"))
                .expect("mkdir");
            std::fs::write(&path, "#!/bin/sh\n").expect("write");
            std::fs::set_permissions(
                &path,
                std::fs::Permissions::from_mode(0o755)
            )
            .expect("chmod");
        }
        assert_eq!(
            find_bin_in_dir(dir.path(), "foo"),
            Some(dir.path().join("usr/bin/foo"))
        );
    }

    /// Ranges and partial versions select the installed builds they accept,
    /// and nothing else: `20` is not `200`, `^20` is not `21`.
    #[test]
    fn store_versions_match_exact_partial_and_ranges() {
        assert!(store_version_matches("20.11.1-1", "20.11.1"));
        assert!(store_version_matches("20.11.1-2", "20.11.1-2"));
        assert!(store_version_matches("20.11.1-1", "20"));
        assert!(store_version_matches("20.11.1-1", "20.11"));
        assert!(!store_version_matches("200.1.0-1", "20"));
        assert!(store_version_matches("20.11.1-1", "^20"));
        assert!(!store_version_matches("21.0.0-1", "^20"));
        assert!(store_version_matches("20.11.1-1", ">=18"));
        assert!(!store_version_matches("16.0.0-1", ">=18"));
        assert!(store_version_matches("1_2.0.0-1", "2.0.0"));
        assert!(!store_version_matches("20.11.1-1", "lts"));
    }

    /// The manifest of the sub-package shipping a program is found next to
    /// it in JSON, as current stores write it.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_program_finds_its_json_manifest() {
        let dir = tempfile::tempdir().expect("temp dir should be created");
        let version_dir = dir.path().join("1.0.0-1");
        let bin = version_dir.join("bin").join("tool");
        std::fs::create_dir_all(version_dir.join("bin")).expect("mkdir");
        std::fs::write(&bin, "").expect("write");
        for (file, sub, listed) in [
            ("manifest-libs.json", "libs", "${pkgstore}/lib/x.so"),
            ("manifest-main.json", "main", "${pkgstore}/bin/tool")
        ] {
            let manifest = serde_json::json!({
                "name": "pkg",
                "version": "1.0.0",
                "sub_package": sub,
                "repo": "core",
                "registry_handle": "zoidberg",
                "package_type": "package",
                "reason": "Direct",
                "scope": "user",
                "bins": null,
                "installed_files": [listed]
            });
            std::fs::write(version_dir.join(file), manifest.to_string())
                .expect("write");
        }
        let (manifest, found_dir) =
            super::owning_manifest(&bin).expect("manifest should be found");
        assert_eq!(manifest.sub_package.as_deref(), Some("main"));
        assert_eq!(found_dir, version_dir);
    }

    /// Looks up `bin` in a scratch directory holding the given
    /// `.tool-versions` contents.
    fn lookup(contents: &str, bin: &str) -> Option<String> {
        let dir = tempfile::tempdir().expect("temp dir should be created");
        std::fs::write(dir.path().join(".tool-versions"), contents)
            .expect("write should succeed");
        find_tool_versions_version_from(bin, dir.path())
            .expect("lookup should not fail")
    }

    /// asdf allows several tool/version pairs on one line. Every one of them
    /// has to be findable, not just the first.
    #[test]
    fn tool_versions_reads_every_pair_on_a_line() {
        let line = "node 20.1.0 ruby 3.2.1 python 3.12.0";
        assert_eq!(lookup(line, "node").as_deref(), Some("20.1.0"));
        assert_eq!(lookup(line, "ruby").as_deref(), Some("3.2.1"));
        assert_eq!(lookup(line, "python").as_deref(), Some("3.12.0"));
    }

    /// One tool per line must keep working, and an absent tool must stay absent
    /// rather than picking up a neighbour's version.
    #[test]
    fn tool_versions_handles_single_pairs_and_missing_tools() {
        let multi = "node 18.0.0\npython 3.11.0\n";
        assert_eq!(lookup(multi, "node").as_deref(), Some("18.0.0"));
        assert_eq!(lookup(multi, "ruby"), None);
    }
}
