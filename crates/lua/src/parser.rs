//! Parser for Zoi package definitions (`.pkg.lua`).
//!
//! This module provides functions to parse Lua package definitions from files
//! or Zoi archives, extracting metadata, dependencies, and other configuration.

use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow};
use mlua::{self, Lua, LuaSerdeExt, Table, Value};
use tar::Archive;
use walkdir::WalkDir;
use zoi_core::{types, utils};
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::functions;
use crate::trace::EvalTrace;

/// Parses a Lua package definition from a Zoi archive (`.zpa` or `.zsa`).
///
/// This function detects the current platform and uses it for resolution.
///
/// # Errors
/// Returns an error if the archive cannot be read, unpacked, or if no
/// `.pkg.lua` is found.
pub fn parse_lua_package_from_archive(
    archive_path: &Path,
    version_override: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<types::Package> {
    let platform = utils::get_platform()?;
    parse_lua_package_from_archive_for_platform(
        archive_path,
        &platform,
        version_override,
        scope,
        quiet
    )
}

/// Parses a Lua package definition from a Zoi archive for a specific platform.
///
/// # Errors
/// Returns an error if the archive cannot be read, unpacked, or if no
/// `.pkg.lua` is found.
pub fn parse_lua_package_from_archive_for_platform(
    archive_path: &Path,
    platform: &str,
    version_override: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<types::Package> {
    let file = fs::File::open(archive_path)?;
    let decoder = ZstdDecoder::new(file)?;
    let mut archive = Archive::new(decoder);
    let temp_dir = tempfile::Builder::new()
        .prefix("zoi-arch-parse-")
        .tempdir()?;
    // Everything but a pooled archive's payload (`pool/`), which can be
    // hundreds of megabytes and is never read here: unpacking it would only
    // fill the temporary directory (often a small tmpfs).
    for entry in archive.entries()? {
        let mut entry = entry?;
        let in_pool = entry.path()?.components().find_map(|c| match c {
            std::path::Component::Normal(part) => Some(part == "pool"),
            _ => None
        });
        if in_pool != Some(true) {
            entry.unpack_in(temp_dir.path())?;
        }
    }

    let mut pkg_lua = select_root_definition(temp_dir.path())?;
    if pkg_lua.is_none() {
        for entry in WalkDir::new(temp_dir.path())
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.file_name().to_string_lossy().ends_with(".pkg.lua") {
                pkg_lua = Some(entry.path().to_path_buf());
                break;
            }
        }
    }

    let pkg_lua_path =
        pkg_lua.ok_or_else(|| anyhow!("No .pkg.lua in archive"))?;
    // An archive built with `--version-override` records the version it was
    // built as; its definition still names its own.
    let recorded = recorded_package_version(temp_dir.path())?;
    let mut package = parse_lua_package_from_file_for_platform(
        pkg_lua_path
            .to_str()
            .ok_or_else(|| anyhow!("Invalid path"))?,
        platform,
        version_override.or(recorded.as_deref()),
        scope,
        quiet
    )?;
    if version_override.is_none()
        && let Some(version) = recorded
    {
        package.version = Some(version);
    }
    Ok(package)
}

/// The key under which `zoi package build --version-override` records the
/// version it built in an archive's `manifest.json`.
pub const PACKAGE_VERSION_KEY: &str = "package_version";

/// The version an extracted archive's root `manifest.json` records under
/// [`PACKAGE_VERSION_KEY`], if any.
///
/// # Errors
///
/// Returns an error if the recorded version is not a plain version.
fn recorded_package_version(dir: &Path) -> Result<Option<String>> {
    let Ok(bytes) = fs::read(dir.join("manifest.json")) else {
        return Ok(None);
    };
    let version = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|value| {
            value
                .get(PACKAGE_VERSION_KEY)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        });
    if let Some(version) = &version {
        validate_package_version("manifest package_version", version)?;
    }
    Ok(version)
}

/// Picks the package's own definition among the top-level `*.pkg.lua`
/// files of an extracted archive, as `zoi package build` does: the signed
/// one, else the one the bundle marker (`.zoi-prepared`) names, else the
/// first by name. A source bundle can also carry the recipes of local
/// dependencies next to its own.
///
/// # Errors
///
/// Returns an error if the directory cannot be read.
fn select_root_definition(dir: &Path) -> Result<Option<std::path::PathBuf>> {
    let mut definitions = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".pkg.lua") && entry.file_type()?.is_file() {
            definitions.push(name);
        }
    }
    definitions.sort();
    let signed = definitions
        .iter()
        .find(|name| dir.join(format!("{name}.sig")).is_file());
    let marked = fs::read_to_string(dir.join(".zoi-prepared"))
        .ok()
        .map(|name| name.trim().to_string())
        .and_then(|name| definitions.iter().find(|d| **d == name));
    Ok(signed
        .or(marked)
        .or_else(|| definitions.first())
        .map(|name| dir.join(name)))
}

/// Parses a Lua package definition from either a file or an archive for a
/// specific platform.
///
/// # Errors
/// Returns an error if the file or archive cannot be read or parsed.
pub fn parse_lua_package_for_platform(
    file_path: &str,
    platform: &str,
    version_override: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<types::Package> {
    let path = Path::new(file_path);
    if path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("zpa") || ext.eq_ignore_ascii_case("zsa")
    }) {
        return parse_lua_package_from_archive_for_platform(
            path,
            platform,
            version_override,
            scope,
            quiet
        );
    }
    let lua_code = fs::read_to_string(file_path)?;
    if let Some(package) = crate::eval_cache::lookup(
        file_path,
        platform,
        version_override,
        scope,
        &lua_code
    ) {
        return Ok(package);
    }
    let (package, trace) = evaluate_lua_package(
        functions::LuaEnvMode::Metadata,
        file_path,
        &lua_code,
        platform,
        version_override,
        scope,
        quiet
    )?;
    crate::eval_cache::store(
        file_path,
        platform,
        version_override,
        scope,
        &lua_code,
        &trace,
        &package
    );
    Ok(package)
}

/// Parses the recipe at `file_path` as [`parse_lua_package`] does, but without
/// network access: for reading through recipes nobody asked for, as when a
/// registry is indexed. One that fetches something fails.
///
/// # Errors
///
/// Returns an error if the file cannot be read or evaluated.
pub fn parse_lua_package_for_index(file_path: &str) -> Result<types::Package> {
    let platform = utils::get_platform()?;
    let lua_code = fs::read_to_string(file_path)?;
    // An evaluation that used the network is never kept.
    if let Some(package) =
        crate::eval_cache::lookup(file_path, &platform, None, None, &lua_code)
    {
        return Ok(package);
    }
    parse_lua_package_traced(file_path, &platform, None, None, true)
        .map(|(package, _)| package)
}

/// Parses the recipe at `file_path`, of an archive nobody agreed to install
/// yet, for this platform and as the version `version_override`: without a
/// network, commands or writing, and without keeping anything of it.
///
/// # Errors
///
/// Returns an error if the file cannot be read or evaluated.
pub fn parse_lua_package_sealed(
    file_path: &str,
    version_override: Option<&str>
) -> Result<types::Package> {
    let platform = utils::get_platform()?;
    let lua_code = fs::read_to_string(file_path)?;
    evaluate_lua_package(
        functions::LuaEnvMode::Index,
        file_path,
        &lua_code,
        &platform,
        version_override,
        None,
        true
    )
    .map(|(package, _)| package)
}

/// Evaluates the recipe at `file_path` for `platform` without network access
/// (never reusing a kept evaluation) and returns the package with what the
/// evaluation read from the host ([`EvalTrace::host_keys`] tells whether the
/// result holds on other hosts). The evaluation is kept for later runs when it
/// can be.
///
/// # Errors
///
/// Returns an error if the file cannot be read or evaluated.
pub fn parse_lua_package_traced(
    file_path: &str,
    platform: &str,
    version_override: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<(types::Package, EvalTrace)> {
    let lua_code = fs::read_to_string(file_path)?;
    let (package, trace) = evaluate_lua_package(
        functions::LuaEnvMode::Index,
        file_path,
        &lua_code,
        platform,
        version_override,
        scope,
        quiet
    )?;
    crate::eval_cache::store(
        file_path,
        platform,
        version_override,
        scope,
        &lua_code,
        &trace,
        &package
    );
    Ok((package, trace))
}

/// Parses a Lua package definition from a file for a specific platform,
/// always evaluating it (a definition unpacked from an archive lives in a
/// temporary directory, so keeping its evaluation would be of no use).
fn parse_lua_package_from_file_for_platform(
    file_path: &str,
    platform: &str,
    version_override: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<types::Package> {
    let lua_code = fs::read_to_string(file_path)?;
    evaluate_lua_package(
        functions::LuaEnvMode::Metadata,
        file_path,
        &lua_code,
        platform,
        version_override,
        scope,
        quiet
    )
    .map(|(package, _)| package)
}

/// Evaluates the recipe `lua_code` (read from `file_path`) for a specific
/// platform: sets up the metadata environment, executes the script and
/// extracts the package it describes, with what it read from the host.
fn evaluate_lua_package(
    mode: functions::LuaEnvMode,
    file_path: &str,
    lua_code: &str,
    platform: &str,
    version_override: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<(types::Package, EvalTrace)> {
    let lua = Lua::new();
    crate::limits::limit_evaluation(&lua)
        .map_err(|e| anyhow!("Failed to set up Lua: {e}"))?;

    // Parsing only reads metadata. Package scripts are evaluated without any
    // API that runs commands or writes to the host; lifecycle functions are
    // merely defined here and only executed later in a full build
    // environment.
    functions::setup_lua_environment_with_mode(
        &lua,
        mode,
        platform,
        version_override,
        Some(file_path),
        None,
        None,
        None,
        None,
        scope,
        None,
        quiet
    )
    .map_err(|e| {
        anyhow!("Failed to setup Lua environment for '{file_path}': {e}")
    })?;

    // Named after the recipe, so errors point at its file and line.
    let chunk_name = file_path.to_string();
    lua.load(lua_code)
        .set_name(format!("@{chunk_name}"))
        // Never compiled code, which Luau runs unchecked.
        .set_mode(mlua::chunk::ChunkMode::Text)
        .exec()
        .map_err(|e| {
            use colored::Colorize;
            let error_msg = format!("{e}");
            let enriched_msg = if let Some(line) =
                extract_line_number(&error_msg, &chunk_name)
            {
                let lines: Vec<&str> = lua_code.lines().collect();
                if let Some(code_line) =
                    lines.get((line as usize).saturating_sub(1))
                {
                    format!(
                        "{}\n\n{} | {}\n   | ^",
                        error_msg.red().bold(),
                        format!("{line:4}").dimmed(),
                        code_line.cyan()
                    )
                } else {
                    error_msg
                }
            } else {
                error_msg
            };
            anyhow!(
                "Failed to execute Lua package file \
                 '{file_path}':\n{enriched_msg}"
            )
        })?;

    let final_pkg_meta: Table = lua
        .globals()
        .get("__ZoiPackageMeta")
        .map_err(|e| anyhow!(e.to_string()))?;
    let final_pkg_deps: Table = lua
        .globals()
        .get("__ZoiPackageDeps")
        .map_err(|e| anyhow!(e.to_string()))?;
    let final_pkg_updates: Table = lua
        .globals()
        .get("__ZoiPackageUpdates")
        .map_err(|e| anyhow!(e.to_string()))?;
    let final_pkg_hooks: Table = lua
        .globals()
        .get("__ZoiPackageHooks")
        .map_err(|e| anyhow!(e.to_string()))?;
    let final_pkg_service: Table = lua
        .globals()
        .get("__ZoiPackageService")
        .map_err(|e| anyhow!(e.to_string()))?;

    let mut package: types::Package = lua
        .from_value(Value::Table(final_pkg_meta.clone()))
        .map_err(|e| {
            anyhow!(
                "Failed to parse 'metadata' block in package file \
                 '{file_path}':\n{e}"
            )
        })?;

    // `zoios` unset means the package works on every system. Read as an
    // optional boolean: as a plain `bool`, Lua's nil converts to false,
    // which made every package without it "not for ZoiOS".
    package.zoios = final_pkg_meta.get::<Option<bool>>("zoios").ok().flatten();

    // A recipe with release channels may set only `versions`: its version is
    // then the one being evaluated, or else its stable channel, so whoever
    // reads it (installing an archive, say) has one.
    if package.version.is_none() {
        package.version = version_override.map(str::to_string).or_else(|| {
            package
                .versions
                .as_ref()
                .and_then(|v| v.get("stable").cloned())
        });
    }

    // A `compat(args)` function checks the host at install time (see
    // `compat` in the install crate).
    package.compat_fn = lua.globals().get::<mlua::Function>("compat").is_ok();
    // Only install planning marks a package for a private install.
    package.install_private = false;
    // Detected dependencies come from built archives, never from a recipe.
    package.detected_deps = None;
    package.sub_detected_deps = None;

    package.dependencies = if final_pkg_deps.is_empty() {
        None
    } else {
        Some(lua.from_value(Value::Table(final_pkg_deps)).map_err(|e| {
            anyhow!(
                "Failed to parse 'dependencies' block in package file \
                 '{file_path}':\n{e}"
            )
        })?)
    };

    package.updates = if final_pkg_updates.is_empty() {
        None
    } else {
        Some(
            lua.from_value(Value::Table(final_pkg_updates))
                .map_err(|e| {
                    anyhow!(
                        "Failed to parse 'updates' block in package file \
                         '{file_path}':
{e}"
                    )
                })?
        )
    };

    package.hooks = if final_pkg_hooks.is_empty() {
        None
    } else {
        Some(lua.from_value(Value::Table(final_pkg_hooks)).map_err(|e| {
            anyhow!(
                "Failed to parse 'hooks' block in package file '{file_path}':
{e}"
            )
        })?)
    };

    package.service = if final_pkg_service.is_empty() {
        None
    } else {
        Some(
            lua.from_value(Value::Table(final_pkg_service))
                .map_err(|e| {
                    anyhow!(
                        "Failed to parse 'service' block in package file \
                         '{file_path}':
{e}"
                    )
                })?
        )
    };
    if let Some(service) = &package.service {
        zoi_core::service::validate(service).map_err(|e| {
            anyhow!(
                "Invalid 'service' block in package file '{file_path}': {e}"
            )
        })?;
    }

    validate_package_identity(&package).map_err(|e| {
        anyhow!("Invalid metadata in package file '{file_path}': {e}")
    })?;

    let trace = lua
        .app_data_ref::<crate::trace::SharedTrace>()
        .map(|trace| trace.borrow().clone())
        .unwrap_or_default();
    Ok((package, trace))
}

/// Checks that a package's name, version, revision and sub-package names
/// are each a single, plain path component, and that its repository is made
/// of such.
///
/// They become parts of archive names, build directories and store paths,
/// so a value such as `../../evil` or `1.0/../../x` would point those
/// outside the directories they belong in.
///
/// # Errors
///
/// Returns an error naming the first value that is not allowed.
pub fn validate_package_identity(package: &types::Package) -> Result<()> {
    validate_package_name("name", &package.name)?;
    let repo = package.repo.strip_prefix('@').unwrap_or(&package.repo);
    if !repo.is_empty() {
        utils::validate_relative_name(repo).map_err(|e| {
            anyhow!("repo '{}' is not allowed: {e}", repo.escape_debug())
        })?;
    }
    // A version may name a URL the version is read from; what it resolves
    // to is checked where it is used (see `validate_package_version`).
    let is_url =
        |v: &str| v.starts_with("http://") || v.starts_with("https://");
    if let Some(version) = package.version.as_deref().filter(|v| !is_url(v)) {
        validate_package_version("version", version)?;
    }
    for (channel, version) in package.versions.iter().flatten() {
        if !is_url(version) {
            validate_package_version(&format!("versions.{channel}"), version)?;
        }
    }
    validate_package_version("revision", &package.revision)?;
    for sub in package.sub_packages.iter().flatten() {
        validate_package_name("sub_packages entry", sub)?;
    }
    for sub in package.main_subs.iter().flatten() {
        validate_package_name("main_subs entry", sub)?;
    }
    Ok(())
}

/// Checks a package or sub-package name: ASCII letters, digits, `.`, `_`,
/// `+` and `-`, not starting with `.` or `-`.
///
/// # Errors
///
/// Returns an error when `value` is not such a name.
pub fn validate_package_name(field: &str, value: &str) -> Result<()> {
    validate_component(field, value, &['.', '_', '+', '-'])
}

/// Checks a version or revision: ASCII letters, digits, `.`, `_`, `+`, `~`
/// and `-`, not starting with `.` or `-`.
///
/// # Errors
///
/// Returns an error when `value` is not such a version.
pub fn validate_package_version(field: &str, value: &str) -> Result<()> {
    validate_component(field, value, &['.', '_', '+', '~', '-'])
}

/// Checks that `value` is non-empty, made of ASCII letters, digits and
/// `extra`, and does not start with `.` or `-` (so it is never `.`, `..`,
/// a hidden file or an option).
fn validate_component(field: &str, value: &str, extra: &[char]) -> Result<()> {
    let allowed = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c));
    if value.is_empty()
        || value.starts_with(['.', '-'])
        || !allowed
        || value.len() > 128
    {
        return Err(anyhow!(
            "{field} '{}' is not allowed: use only ASCII letters, digits and \
             {}, not starting with '.' or '-' (at most 128 characters).",
            value.escape_debug(),
            extra
                .iter()
                .map(|c| format!("'{c}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(())
}

/// Parses a Lua package definition from either a file or an archive.
///
/// This function detects the current platform and uses it for resolution.
///
/// # Errors
/// Returns an error if the file or archive cannot be read or parsed.
pub fn parse_lua_package(
    file_path: &str,
    version_override: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<types::Package> {
    let platform = utils::get_platform()?;
    parse_lua_package_for_platform(
        file_path,
        &platform,
        version_override,
        scope,
        quiet
    )
}

/// Extracts the line number from a Lua error message.
fn extract_line_number(error: &str, chunk_name: &str) -> Option<u32> {
    // `<chunk>:10: error message`, where the chunk is the recipe's path, or
    // `[string "code"]:10: error message` for an unnamed chunk.
    let after = error
        .find(&format!("{chunk_name}:"))
        .and_then(|idx| error.get(idx + chunk_name.len() + 1..))
        .or_else(|| error.find("]:").and_then(|idx| error.get(idx + 2..)))?;
    let colon_idx = after.find(':')?;
    after.get(..colon_idx)?.parse::<u32>().ok()
}
