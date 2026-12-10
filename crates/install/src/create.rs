//! App creation logic.

use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow};
use colored::Colorize;
use mlua::LuaSerdeExt;
use tar::Archive;
use tempfile::Builder;
use zoi_core::{types, utils};
use zoi_package as package;
use zoi_plugins::PluginManager;
use zoi_resolver as resolver;
use zstd::stream::read::Decoder as ZstdDecoder;

/// Resolves a template-relative destination without allowing the template to
/// write outside the app directory.
fn create_destination_path(
    destination_dir: &Path,
    relative_path: &str
) -> Result<std::path::PathBuf> {
    let relative_path = Path::new(relative_path);
    if !utils::is_safe_path(destination_dir, relative_path) {
        return Err(anyhow!(
            "App template destination escapes the app directory: {}",
            relative_path.display()
        ));
    }
    utils::safe_join(destination_dir, relative_path)
}

/// The placeholder an app template writes where the created app's name
/// goes, in file contents and in file and directory names.
pub const APP_NAME_PLACEHOLDER: &str = "${appname}";

/// Replaces [`APP_NAME_PLACEHOLDER`] with `app_name` in the names and the
/// (UTF-8 text) contents of every file below `dir`. Binary files are left
/// alone.
///
/// # Errors
///
/// Returns an error if a file cannot be read, written or renamed.
pub fn substitute_app_name(dir: &Path, app_name: &str) -> Result<()> {
    // Children before their directory, so renaming a directory does not
    // invalidate the paths still to visit.
    for entry in walkdir::WalkDir::new(dir).contents_first(true) {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type().is_file()
            && let Ok(content) = fs::read_to_string(path)
            && content.contains(APP_NAME_PLACEHOLDER)
        {
            fs::write(path, content.replace(APP_NAME_PLACEHOLDER, app_name))?;
        }
        if path != dir
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.contains(APP_NAME_PLACEHOLDER)
        {
            let renamed = path
                .with_file_name(name.replace(APP_NAME_PLACEHOLDER, app_name));
            if renamed.exists() {
                return Err(anyhow!(
                    "App template file '{}' would overwrite '{}'.",
                    path.display(),
                    renamed.display()
                ));
            }
            fs::rename(path, renamed)?;
        }
    }
    Ok(())
}

/// Counts the files and symlinks below `dir`.
fn count_files(dir: &Path) -> usize {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| !entry.file_type().is_dir())
        .count()
}

/// Extracts an app from a ZPA archive to a destination directory, with
/// [`APP_NAME_PLACEHOLDER`] replaced by `app_name`.
///
/// # Errors
///
/// Returns an error if the archive is not an app template, maps no files to
/// `${createpkgdir}`, or cannot be extracted.
pub fn install_app_from_archive(
    archive_path: &Path,
    destination_dir: &Path,
    app_name: &str
) -> Result<()> {
    println!(
        "Extracting app to '{}'...",
        destination_dir.display().to_string().cyan()
    );
    // The template is staged and filled in, then copied only when none of
    // its files is already in the destination: an existing file is never
    // replaced.
    let staging = Builder::new().prefix("zoi-create-stage-").tempdir()?;
    extract_app_template(archive_path, staging.path())?;
    if count_files(staging.path()) == 0 {
        return Err(anyhow!(
            "The app template provides no files: nothing in it is installed \
             to ${{createpkgdir}} (the template's files must be staged there, \
             for the project scope)."
        ));
    }
    substitute_app_name(staging.path(), app_name)?;
    let conflicts = existing_files(staging.path(), destination_dir)?;
    if !conflicts.is_empty() {
        return Err(anyhow!(
            "Not creating the app: these files already exist in '{}' and \
             would be replaced:\n  {}\nMove them away, or create the app in \
             another directory.",
            destination_dir.display(),
            conflicts
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n  ")
        ));
    }
    fs::create_dir_all(destination_dir)?;
    utils::copy_dir_all(staging.path(), destination_dir)?;
    Ok(())
}

/// The files (and symlinks) below `staging` that already exist at the
/// same relative path below `destination_dir`, relative and sorted.
fn existing_files(
    staging: &Path,
    destination_dir: &Path
) -> Result<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    for entry in walkdir::WalkDir::new(staging) {
        let entry = entry?;
        if entry.file_type().is_dir() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(staging) else {
            continue;
        };
        if fs::symlink_metadata(destination_dir.join(relative)).is_ok() {
            found.push(relative.to_path_buf());
        }
    }
    found.sort();
    Ok(found)
}

/// Extracts the files an app template maps to `${createpkgdir}` into
/// `destination_dir`.
fn extract_app_template(
    archive_path: &Path,
    destination_dir: &Path
) -> Result<()> {
    let file = fs::File::open(archive_path)?;
    let decoder = ZstdDecoder::new(file)?;
    let mut archive = Archive::new(decoder);

    let temp_extract_dir =
        Builder::new().prefix("zoi-create-extract-").tempdir()?;

    archive.unpack(temp_extract_dir.path())?;

    let manifest_path = temp_extract_dir.path().join("manifest.json");
    if !manifest_path.exists() {
        // Fallback to legacy format
        let create_pkg_dir = temp_extract_dir.path().join("data/createpkgdir");
        if !create_pkg_dir.exists() {
            return Err(anyhow!(
                "Archive is not a valid app package: missing 'manifest.json' \
                 or legacy 'data/createpkgdir'."
            ));
        }
        utils::copy_dir_all(&create_pkg_dir, destination_dir)?;
        return Ok(());
    }

    // Pooled format
    let content = fs::read_to_string(&manifest_path)?;
    let pooled_manifest =
        serde_json::from_str::<types::PooledZpaManifest>(&content)?;
    let pool_dir = temp_extract_dir.path().join("pool");

    // App templates usually use the "" sub-package and project scope
    if let Some(sub_mapping) = pooled_manifest.mappings.get("")
        && let Some(scope_mapping) =
            sub_mapping.scopes.get(&types::Scope::Project)
    {
        for mapped_dir in &scope_mapping.dirs {
            if let Some(rel) = mapped_dir.path.strip_prefix("${createpkgdir}/")
            {
                fs::create_dir_all(create_destination_path(
                    destination_dir,
                    rel
                )?)?;
            }
        }
        for mapped_file in &scope_mapping.files {
            if let Some(rel) = mapped_file.dest.strip_prefix("${createpkgdir}/")
            {
                let dest_path = create_destination_path(destination_dir, rel)?;
                if let Some(parent) = dest_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let pool_file =
                    utils::safe_join(&pool_dir, Path::new(&mapped_file.hash))?;
                fs::copy(pool_file, &dest_path)?;
            }
        }
        for mapped_link in &scope_mapping.symlinks {
            if let Some(rel) = mapped_link.link.strip_prefix("${createpkgdir}/")
            {
                let dest_path = create_destination_path(destination_dir, rel)?;
                if let Some(parent) = dest_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                utils::symlink_file(
                    Path::new(&mapped_link.target),
                    &dest_path
                )?;
            }
        }
    }

    Ok(())
}

/// Runs the app creation process.
///
/// This involves resolving the package, building it as an app template,
/// and then installing it to the target directory.
///
/// # Errors
///
/// Returns an error if:
/// - The package cannot be resolved.
/// - The package type is not 'app'.
/// - The build process fails.
/// - The installation to the target directory fails.
pub fn run(
    source: &str,
    app_name: Option<String>,
    yes: bool,
    plugin_manager: Option<&PluginManager>
) -> Result<()> {
    let (pkg, _, _, pkg_lua_path, _, _, _) =
        resolver::resolve::resolve_package_and_version(
            source, None, false, yes
        )?;

    if pkg.package_type != types::PackageType::App {
        return Err(anyhow!(
            "Package '{}' is not of type 'app'. Use 'zoi install' for \
             packages and collections.",
            pkg.name
        ));
    }

    let mut pkg_val = None;
    if let Some(pm) = plugin_manager {
        let v = pm
            .lua
            .to_value(&pkg)
            .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
        pm.trigger_hook("on_pre_create", Some(&v.clone()))?;
        pkg_val = Some(v);
    }

    let dest_name = app_name.unwrap_or_else(|| pkg.name.clone());
    let app_dir = Path::new(&dest_name);

    if app_dir.exists() {
        if app_dir.is_dir() {
            if fs::read_dir(app_dir)?.next().is_some() {
                println!(
                    "{}",
                    format!(
                        "Warning: Directory '{dest_name}' already exists and \
                         is not empty. The app's files are added to it; if \
                         one of them already exists, nothing is created \
                         (existing files are never replaced)."
                    )
                    .yellow()
                );
                if !utils::ask_for_confirmation("Do you want to continue?", yes)
                {
                    return Err(anyhow!("Operation aborted by user."));
                }
            }
        } else {
            return Err(anyhow!(
                "A file with the name '{dest_name}' already exists."
            ));
        }
    }

    println!(
        "Creating app '{}' using template '{}'...",
        dest_name.cyan(),
        pkg.name.green()
    );

    let build_dir = Builder::new().prefix("zoi-create-build-").tempdir()?;

    package::build::run(
        &pkg_lua_path,
        Some("source"),
        &[utils::get_platform()?],
        None,
        zoi_core::types::SignMode::Embed,
        Some(build_dir.path()),
        pkg.version.as_deref(),
        None,
        false,
        "native",
        None,
        false,
        false,
        false
    )?;

    let archive_filename = format!(
        "{}-{}-{}.zpa",
        pkg.name,
        zoi_core::version::file_version(
            pkg.epoch,
            pkg.version.as_deref().unwrap_or_default(),
            &pkg.revision
        ),
        utils::get_platform()?,
    );
    let archive_path = build_dir.path().join(archive_filename);

    if !archive_path.exists() {
        return Err(anyhow!("Build failed to produce an archive."));
    }

    // The app's name as `${appname}` sees it: the directory created.
    let app_name = app_dir.file_name().map_or_else(
        || dest_name.clone(),
        |n| n.to_string_lossy().into_owned()
    );
    install_app_from_archive(&archive_path, app_dir, &app_name)?;

    if let (Some(pm), Some(v)) = (plugin_manager, pkg_val) {
        pm.trigger_hook_nonfatal("on_post_create", Some(&v));
    }

    println!("\n{}", "App created successfully.".green());

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_name_is_substituted_in_names_and_text() {
        let dir = tempfile::tempdir().expect("temp dir");
        let sub = dir.path().join("${appname}-src");
        fs::create_dir_all(&sub).expect("mkdir");
        fs::write(sub.join("${appname}.toml"), "name = \"${appname}\"\n")
            .expect("write");
        fs::write(dir.path().join("logo.bin"), [0xff_u8, 0xfe, 0x00])
            .expect("write");

        substitute_app_name(dir.path(), "demo").expect("substitute");

        let renamed = dir.path().join("demo-src").join("demo.toml");
        assert_eq!(
            fs::read_to_string(renamed).expect("read"),
            "name = \"demo\"\n"
        );
        assert_eq!(
            fs::read(dir.path().join("logo.bin")).expect("read"),
            vec![0xff, 0xfe, 0x00]
        );
    }

    /// Files a template would replace are found, so nothing is copied.
    #[test]
    fn existing_files_are_found_before_copying() {
        let staging = tempfile::tempdir().expect("staging");
        let dest = tempfile::tempdir().expect("dest");
        fs::create_dir_all(staging.path().join("src")).expect("mkdir");
        fs::write(staging.path().join("Cargo.toml"), "new").expect("write");
        fs::write(staging.path().join("src/main.rs"), "new").expect("write");
        fs::write(dest.path().join("Cargo.toml"), "KEEP").expect("write");
        fs::write(dest.path().join("notes.txt"), "mine").expect("write");

        assert_eq!(
            existing_files(staging.path(), dest.path()).expect("walk"),
            [std::path::PathBuf::from("Cargo.toml")]
        );
        fs::remove_file(dest.path().join("Cargo.toml")).expect("rm");
        assert_eq!(
            existing_files(staging.path(), dest.path()).expect("walk"),
            Vec::<std::path::PathBuf>::new()
        );
    }

    #[test]
    fn create_destination_should_reject_parent_traversal() {
        let destination = Path::new("/tmp/zoi-create-test");

        assert!(create_destination_path(destination, "../outside").is_err());
    }
}
