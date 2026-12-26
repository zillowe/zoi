use std::path::PathBuf;
use std::thread;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::{types, utils};
use zoi_deps as dependencies;

use crate::dep_install;

/// Builds a package archive from source.
///
/// This function:
/// - Resolves the appropriate build type for the current platform.
/// - Resolves and installs any required build-time dependencies.
/// - Spawns a build thread to execute the build process defined in the
///   `.pkg.lua`.
/// - Returns the path to the resulting `.zpa` (Zoi Package Archive) file.
/// # Errors
///
/// Returns an error if the build fails, or if build-time dependencies cannot be
/// resolved.
pub fn build_archive(
    pkg_lua_path: &std::path::Path,
    pkg: &types::Package,
    sub_package: Option<&str>,
    build_type_override: Option<&str>,
    pb: Option<&indicatif::ProgressBar>,
    quiet: bool
) -> Result<Option<PathBuf>> {
    let Some(build_type) = zoi_package::build::resolve_build_type(
        build_type_override,
        &pkg.types,
        &pkg.name
    )?
    else {
        if let Some(p) = pb {
            p.finish_with_message(format!(
                "{} Skipping build for '{}': no build types supported.",
                "::".bold().yellow(),
                pkg.name
            ));
        } else if !quiet {
            println!(
                "{} Skipping build for '{}': no build types supported.",
                "::".bold().yellow(),
                pkg.name
            );
        }
        return Ok(None);
    };

    let current_platform = utils::get_platform()?;
    let version = pkg.version.as_deref().ok_or_else(|| {
        anyhow!(
            "Version not resolved for build for package '{}'. This is an \
             internal error.",
            pkg.name
        )
    })?;

    let display_name = if let Some(sub) = sub_package {
        format!("{}:{}", pkg.name, sub)
    } else {
        pkg.name.clone()
    };

    if let Some(p) = pb {
        p.set_message(format!("Building {}...", display_name.cyan()));
        p.set_position(0);
    }

    if !quiet {
        println!("Building {}...", display_name.cyan());
    }

    let mut all_build_deps = Vec::new();

    if let Some(dep_strings) = zoi_package::build::get_build_dependencies(
        pkg_lua_path,
        Some(&build_type),
        &current_platform,
        Some(version),
        quiet
    )? {
        all_build_deps.extend(dep_strings);
    }

    if !all_build_deps.is_empty() {
        if let Some(p) = pb {
            p.set_message(format!(
                "Installing build deps for {}...",
                display_name.cyan()
            ));
        } else if !quiet {
            println!(
                "Installing build dependencies for {}...",
                display_name.cyan()
            );
        }
        let processed = std::sync::Mutex::new(std::collections::HashSet::new());
        let mut installed = Vec::new();
        crate::build_deps::with_steps(pkg.scope, || {
            for dep_str in &all_build_deps {
                let dep = dependencies::parse_dependency_string(dep_str)?;
                dep_install::install_dependency(
                    &dep,
                    dep_install::FOR_BUILD,
                    pkg.scope,
                    true,
                    false,
                    &processed,
                    &mut installed,
                    None
                )?;
            }
            Ok(())
        })?;
    }

    if let Some(p) = pb {
        p.set_message(format!("Building {}...", display_name.cyan()));
    }

    // The archive is written to a private directory, never next to the
    // recipe: that directory may hold the user's own builds under the same
    // file names, or be a registry's source tree.
    remove_abandoned_build_outputs();
    let output_dir = tempfile::Builder::new()
        .prefix(BUILD_OUTPUT_PREFIX)
        .tempdir()?
        .keep();
    std::fs::write(
        output_dir.join(BUILD_OUTPUT_OWNER),
        std::process::id().to_string()
    )?;
    let output_dir_clone = output_dir.clone();
    let pkg_lua_path_clone = pkg_lua_path.to_path_buf();
    let build_type_clone = build_type.clone();
    let current_platform_clone = current_platform.clone();
    let version_clone = version.to_string();
    let sub_packages = sub_package.map(|s| vec![s.to_string()]);

    let build_handle = thread::spawn(move || {
        zoi_package::build::run(
            &pkg_lua_path_clone,
            Some(&build_type_clone),
            std::slice::from_ref(&current_platform_clone),
            None,
            zoi_core::types::SignMode::Embed,
            Some(&output_dir_clone),
            Some(&version_clone),
            sub_packages,
            quiet,
            "native",
            None,
            false,
            false,
            false
        )
    });

    let build_result = build_handle.join().map_err(|_| {
        remove_build_output(&output_dir);
        anyhow!("Build thread panicked for package '{}'", pkg.name)
    })?;

    if let Err(e) = build_result {
        remove_build_output(&output_dir);
        if let Some(p) = pb {
            p.finish_with_message(format!(
                "{}: {}",
                pkg.name.cyan(),
                "Build failed".red()
            ));
        }
        return Err(anyhow!(
            "Build failed for package '{}': {}\nEnable verbose logging with \
             -v to see more details.",
            pkg.name,
            e
        ));
    }

    let archive_path = built_archive_path(
        &output_dir,
        pkg,
        sub_package,
        version,
        &current_platform
    );
    if !archive_path.exists() {
        remove_build_output(&output_dir);
        return Err(anyhow!(
            "Package archive '{}' was not created after a successful build. \
             This is an unexpected error.",
            archive_path.display()
        ));
    }

    if let Some(p) = pb {
        p.set_position(100);
    } else if !quiet {
        println!("Finished building {}.", pkg.name.cyan());
    }

    Ok(Some(archive_path))
}

/// The prefix of the private directories [`build_archive`] writes its
/// archives to.
const BUILD_OUTPUT_PREFIX: &str = "zoi-install-build-";

/// Removes the private directory [`build_archive`] wrote `archive` (and its
/// sidecar files) to, once the archive has been installed or the install
/// failed. Paths outside such a directory are left alone.
pub fn remove_built_archive(archive: &std::path::Path) {
    if let Some(dir) = archive.parent() {
        remove_build_output(dir);
    }
}

/// The file in a [`build_archive`] output directory naming the process that
/// made it.
const BUILD_OUTPUT_OWNER: &str = ".zoi-owner";

/// Removes the output directories of earlier installs whose process is gone
/// (an install that failed after building, or was interrupted, never got to
/// remove its own).
fn remove_abandoned_build_outputs() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(BUILD_OUTPUT_PREFIX)
        {
            continue;
        }
        let Some(pid) = std::fs::read_to_string(path.join(BUILD_OUTPUT_OWNER))
            .ok()
            .and_then(|pid| pid.trim().parse::<u32>().ok())
        else {
            continue;
        };
        // Only Linux has `/proc` to look a process up in.
        let gone = cfg!(target_os = "linux")
            && !std::path::Path::new(&format!("/proc/{pid}")).exists();
        if gone {
            remove_build_output(&path);
        }
    }
}

/// Removes `dir` when it is one of [`build_archive`]'s private output
/// directories; anything else (a user's directory) is never touched.
fn remove_build_output(dir: &std::path::Path) {
    let is_private = dir
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(BUILD_OUTPUT_PREFIX))
        && dir.parent() == Some(std::env::temp_dir().as_path());
    if is_private {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Returns the archive a source build produced for `pkg` in `output_dir`.
///
/// A requested sub-package (`pkg:sub`, including the generated `:debug`)
/// and every archive of a split package are named
/// `<name>-<version>-<platform>.<sub>.zpa`; without a requested sub-package,
/// a split package uses its first `main_subs` entry (or `main`), the same
/// archive a download would fetch. Other packages build
/// `<name>-<version>-<platform>.zpa`, which is also the fallback when no
/// sub-package archive exists.
#[must_use]
pub fn built_archive_path(
    output_dir: &std::path::Path,
    pkg: &types::Package,
    sub_package: Option<&str>,
    version: &str,
    platform: &str
) -> PathBuf {
    let is_split = pkg.sub_packages.as_ref().is_some_and(|s| !s.is_empty());
    let sub_id = sub_package.filter(|s| !s.is_empty()).or_else(|| {
        is_split.then(|| {
            pkg.main_subs
                .as_ref()
                .and_then(|m| m.first().map(String::as_str))
                .unwrap_or("main")
        })
    });

    let name = &pkg.name;
    let version =
        zoi_core::version::file_version(pkg.epoch, version, &pkg.revision);
    let plain = output_dir.join(format!("{name}-{version}-{platform}.zpa"));
    sub_id
        .map(|sub| {
            output_dir.join(format!("{name}-{version}-{platform}.{sub}.zpa"))
        })
        .filter(|path| path.exists())
        .unwrap_or(plain)
}

#[cfg(test)]
mod tests {
    use super::{BUILD_OUTPUT_PREFIX, remove_built_archive};

    #[test]
    fn an_archive_next_to_a_recipe_is_never_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = dir.path().join("pkg-1.0.0-1-linux-amd64.zpa");
        std::fs::write(&archive, b"user's own build").expect("write");
        remove_built_archive(&archive);
        assert!(archive.exists());
    }

    #[test]
    fn the_private_build_directory_is_removed_with_its_sidecars() {
        let dir = tempfile::Builder::new()
            .prefix(BUILD_OUTPUT_PREFIX)
            .tempdir()
            .expect("tempdir")
            .keep();
        let archive = dir.join("pkg-1.0.0-1-linux-amd64.zpa");
        std::fs::write(&archive, b"built").expect("write");
        std::fs::write(dir.join("pkg-1.0.0-1-linux-amd64.zpa.hash"), b"h")
            .expect("write");
        remove_built_archive(&archive);
        assert!(!dir.exists());
    }
}
