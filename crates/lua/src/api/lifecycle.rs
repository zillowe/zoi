use std::fs;
use std::path::{Path, PathBuf};

use mlua::{self, Lua, LuaSerdeExt, Table, Value};

/// Resolves `file_name` relative to the directory containing the package file
/// at `package_file`, refusing absolute paths, `..` components and symlinks
/// that lead outside that directory.
fn resolve_in_package_dir(
    package_file: &Path,
    file_name: &str
) -> Result<std::path::PathBuf, mlua::Error> {
    let parent = package_file.parent().ok_or_else(|| {
        mlua::Error::RuntimeError(
            "Could not determine parent directory of package file".to_string()
        )
    })?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    zoi_core::utils::safe_join(parent, Path::new(file_name)).map_err(|e| {
        mlua::Error::RuntimeError(format!(
            "'{file_name}' must be a path inside the package directory: {e}"
        ))
    })
}

/// Exposes the core Package DSL and lifecycle functions to the Lua environment.
///
/// This module defines the primary entry points for a `.pkg.lua` script:
/// - `metadata`: Defines the static `Package` struct fields.
/// - `dependencies`: Defines the runtime and build dependency graph.
/// - `prepare`/`build`/`package`: Placeholder functions that the maintainer
///   overrides to define the build logic.
/// - `IMPORT`/`INCLUDE`: Helpers for modular package definitions.
///
/// These functions bridge the declarative metadata and the imperative build
/// logic. Adds the `IMPORT` function to the Lua environment for importing data
/// from other files.
///
/// # Errors
///
/// Returns an error if the `IMPORT` function cannot be set in the global
/// environment.
pub fn add_import_util(
    lua: &Lua,
    current_path: &Path
) -> Result<(), mlua::Error> {
    let current_path_buf = current_path.to_path_buf();
    let import_fn = lua.create_function(move |lua, file_name: String| {
        if let Ok(refs) = lua.globals().get::<Table>("__ZoiReferencedFiles") {
            let _ = refs.push(file_name.clone());
        }
        let path = resolve_in_package_dir(&current_path_buf, &file_name)?;
        let content = fs::read_to_string(&path).map_err(|e| {
            mlua::Error::RuntimeError(format!(
                "IMPORT: cannot read '{file_name}': {e}"
            ))
        })?;

        if let Some(extension) = path.extension().and_then(|s| s.to_str()) {
            match extension {
                "json" => {
                    let value: serde_json::Value =
                        serde_json::from_str(&content).map_err(|e| {
                            mlua::Error::RuntimeError(e.to_string())
                        })?;
                    return lua.to_value(&value);
                }
                "yaml" | "yml" => {
                    let value: serde_yaml::Value =
                        serde_yaml::from_str(&content).map_err(|e| {
                            mlua::Error::RuntimeError(e.to_string())
                        })?;
                    return lua.to_value(&value);
                }
                "toml" => {
                    let value: toml::Value =
                        toml::from_str(&content).map_err(|e| {
                            mlua::Error::RuntimeError(e.to_string())
                        })?;
                    return lua.to_value(&value);
                }
                _ => {
                    return lua.to_value(&content);
                }
            }
        }

        lua.to_value(&content)
    })?;
    lua.globals().set("IMPORT", import_fn)?;
    Ok(())
}

/// Adds the `INCLUDE` function to the Lua environment for executing other Lua
/// files.
///
/// # Errors
///
/// Returns an error if the `INCLUDE` function cannot be set in the global
/// environment.
pub fn add_include_util(
    lua: &Lua,
    current_path: &Path
) -> Result<(), mlua::Error> {
    let current_path_buf = current_path.to_path_buf();
    let include_fn = lua.create_function(
        move |lua, file_name: String| -> Result<(), mlua::Error> {
            if let Ok(refs) = lua.globals().get::<Table>("__ZoiReferencedFiles")
            {
                let _ = refs.push(file_name.clone());
            }
            let path = resolve_in_package_dir(&current_path_buf, &file_name)?;
            let code = fs::read_to_string(path)
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            lua.load(&code)
                .set_mode(mlua::chunk::ChunkMode::Text)
                .exec()?;
            Ok(())
        }
    )?;
    lua.globals().set("INCLUDE", include_fn)?;
    Ok(())
}

/// The directory, at a registry's root (next to its `repo.yaml`), that holds
/// the shared Lua modules recipes load with `REQUIRE`.
pub const LUA_UTILS_DIR: &str = "lua-utils";

/// Whether `name` can name a module of [`LUA_UTILS_DIR`]: lowercase letters,
/// digits, `-` and `_`, starting with a letter or digit, so it is one plain
/// file name.
#[must_use]
pub fn is_lua_util_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'
        })
}

/// The file `REQUIRE(name)` loads for the recipe at `package_file`:
/// `lua-utils/<name>.lua` next to the recipe (where a `.zsa` bundle puts the
/// modules it carries), or else in the root of the registry the recipe is in
/// (the nearest directory above it with a `repo.yaml`). `None` when neither
/// has it, or the file found leads (through symlinks) outside its
/// `lua-utils` directory.
#[must_use]
pub fn resolve_lua_util(package_file: &Path, name: &str) -> Option<PathBuf> {
    if !is_lua_util_name(name) {
        return None;
    }
    let package_dir = package_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let package_dir = fs::canonicalize(package_dir).ok()?;
    let registry_root = package_dir
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("repo.yaml").is_file());
    std::iter::once(package_dir.as_path())
        .chain(registry_root)
        .find_map(|dir| {
            let utils_dir = dir.join(LUA_UTILS_DIR);
            // Few recipes have modules of their own.
            if !utils_dir.is_dir() {
                return None;
            }
            let utils_dir = fs::canonicalize(utils_dir).ok()?;
            let file =
                fs::canonicalize(utils_dir.join(format!("{name}.lua"))).ok()?;
            (file.starts_with(&utils_dir) && file.is_file()).then_some(file)
        })
}

/// The module names `code` passes to `REQUIRE` as string literals
/// (`REQUIRE("autotools")`, `REQUIRE "autotools"`), each once, in order.
#[must_use]
pub fn required_lua_util_names(code: &str) -> Vec<String> {
    let Ok(re) = regex::Regex::new(r#"\bREQUIRE\s*\(?\s*["']([^"']*)["']"#)
    else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for name in re.captures_iter(code).filter_map(|c| c.get(1)) {
        if !names.iter().any(|n| n == name.as_str()) {
            names.push(name.as_str().to_string());
        }
    }
    names
}

/// Lua code that makes the stand-in `REQUIRE` returns for a module it cannot
/// find: any use of it fails, naming the module.
const MISSING_LUA_UTIL: &str = r#"
local name = ...
local function missing()
    error("REQUIRE: lua-utils/" .. name .. ".lua was not found next to "
        .. "the recipe or in its registry", 2)
end
return setmetatable({}, {
    __index = function() return missing end,
    __call = missing,
})
"#;

/// Adds the `REQUIRE` function, which loads a shared module of the recipe's
/// registry (see [`resolve_lua_util`]) and returns what it returns, running
/// it once per name.
///
/// A module that cannot be found gives a stand-in that fails only when used:
/// an installed package keeps only its recipe, whose metadata is read again
/// later, while shared code only runs in the build's lifecycle functions.
/// `zoi package doctor` and bundling report a missing module.
///
/// # Errors
///
/// Returns an error if the function cannot be set in the global environment.
pub fn add_require_util(
    lua: &Lua,
    current_path: &Path
) -> Result<(), mlua::Error> {
    const CACHE: &str = "__zoi_lua_utils";
    lua.set_named_registry_value(CACHE, lua.create_table()?)?;
    let package_file = current_path.to_path_buf();
    let require_fn = lua.create_function(move |lua, name: String| {
        if !is_lua_util_name(&name) {
            return Err(mlua::Error::RuntimeError(format!(
                "REQUIRE: '{name}' is not a module name (lowercase letters, \
                 digits, '-' and '_')"
            )));
        }
        let cache: Table = lua.named_registry_value(CACHE)?;
        if let Ok(loaded) = cache.raw_get::<Value>(name.as_str())
            && !loaded.is_nil()
        {
            return Ok(loaded);
        }
        // While metadata is read, the evaluation holds for as long as its
        // modules are the same.
        let record = |digest: Option<String>| {
            if let Some(trace) = lua.app_data_ref::<crate::trace::SharedTrace>()
            {
                trace.borrow_mut().modules.insert(name.clone(), digest);
            }
        };
        let Some(path) = resolve_lua_util(&package_file, &name) else {
            record(None);
            return lua
                .load(MISSING_LUA_UTIL)
                .set_name("=REQUIRE")
                .call::<Value>(name);
        };
        if let Ok(used) = lua.globals().get::<Table>("__ZoiLuaUtils") {
            used.raw_set(name.as_str(), path.to_string_lossy().to_string())?;
        }
        let code = fs::read_to_string(&path).map_err(|e| {
            mlua::Error::RuntimeError(format!(
                "REQUIRE: cannot read '{}': {e}",
                path.display()
            ))
        })?;
        record(Some(zoi_core::hash::bytes_digest(code.as_bytes())));
        let module = lua
            .load(&code)
            .set_name(format!("={LUA_UTILS_DIR}/{name}.lua"))
            .set_mode(mlua::chunk::ChunkMode::Text)
            .call::<Value>(())?;
        // A module that returns nothing still counts as loaded.
        let module = if module.is_nil() {
            Value::Boolean(true)
        } else {
            module
        };
        cache.raw_set(name.as_str(), module.clone())?;
        Ok(module)
    })?;
    lua.globals().set("REQUIRE", require_fn)?;
    Ok(())
}

/// Adds core lifecycle functions (`metadata`, `dependencies`, `hooks`, etc.) to
/// the Lua environment.
///
/// # Errors
///
/// Returns an error if any of the lifecycle functions cannot be set in the
/// global environment.
pub fn add_package_lifecycle_functions(lua: &Lua) -> Result<(), mlua::Error> {
    let metadata_fn = lua.create_function(move |lua, pkg_def: Table| {
        if let Ok(meta_table) = lua.globals().get::<Table>("__ZoiPackageMeta")
            && let Ok(pkg_global) = lua.globals().get::<Table>("PKG")
        {
            for pair in pkg_def.pairs::<Value, Value>() {
                let (key, value) = pair?;
                meta_table.set(key.clone(), value.clone())?;
                pkg_global.set(key, value)?;
            }
        }
        Ok(())
    })?;
    lua.globals().set("metadata", metadata_fn)?;

    let dependencies_fn =
        lua.create_function(move |lua, deps_def: Table| {
            if let Ok(deps_table) =
                lua.globals().get::<Table>("__ZoiPackageDeps")
            {
                for pair in deps_def.pairs::<String, Value>() {
                    let (key, value) = pair?;
                    deps_table.set(key, value)?;
                }
            }
            Ok(())
        })?;
    lua.globals().set("dependencies", dependencies_fn)?;

    let updates_fn = lua.create_function(move |lua, updates_list: Table| {
        if let Ok(updates_table) =
            lua.globals().get::<Table>("__ZoiPackageUpdates")
        {
            for pair in updates_list.pairs::<Value, Table>() {
                let (_, update_info) = pair?;
                updates_table.push(update_info)?;
            }
        }
        Ok(())
    })?;
    lua.globals().set("updates", updates_fn)?;

    let hooks_fn = lua.create_function(move |lua, hooks_def: Table| {
        if let Ok(hooks_table) = lua.globals().get::<Table>("__ZoiPackageHooks")
        {
            for pair in hooks_def.pairs::<String, Value>() {
                let (key, value) = pair?;
                hooks_table.set(key, value)?;
            }
        }
        Ok(())
    })?;
    lua.globals().set("hooks", hooks_fn)?;

    let service_fn = lua.create_function(move |lua, service_def: Table| {
        if let Ok(service_table) =
            lua.globals().get::<Table>("__ZoiPackageService")
        {
            for pair in service_def.pairs::<String, Value>() {
                let (key, value) = pair?;
                service_table.set(key, value)?;
            }
        }
        Ok(())
    })?;
    lua.globals().set("service", service_fn)?;

    let prepare_fn = lua.create_function(|_, _: mlua::MultiValue| Ok(()))?;
    lua.globals().set("prepare", prepare_fn)?;
    let package_fn = lua.create_function(|_, _: mlua::MultiValue| Ok(()))?;
    lua.globals().set("package", package_fn)?;
    let test_fn = lua.create_function(|_, _: mlua::MultiValue| Ok(true))?;
    lua.globals().set("test", test_fn)?;
    let uninstall_fn = lua.create_function(|_, _: mlua::MultiValue| Ok(()))?;
    lua.globals().set("uninstall", uninstall_fn)?;

    Ok(())
}
