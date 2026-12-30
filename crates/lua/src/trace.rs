//! What a recipe read from its host while its metadata was evaluated.
//!
//! A metadata evaluation depends on the recipe's text, the platform, the
//! version and scope it is evaluated for, and on whatever else the recipe
//! reads: `SYSTEM.DISTRO`, the user's home in `PKG.home`, the working
//! directory in `LOCATION.TEMPLATE`, a file through `UTILS.FS.exists`, a
//! web page through `UTILS.FETCH.url`. In metadata mode those values are
//! served through tables that record each read ([`EvalTrace`]), so an
//! evaluation can be reused for as long as the values it read are the same
//! ([`crate::eval_cache`]), and an index can tell recipes that branch on
//! the host apart from those that do not ([`EvalTrace::host_keys`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use mlua::{Lua, Table, Value};
use zoi_core::utils;

/// The host values one metadata evaluation read, and the calls it made
/// whose result cannot be checked again later.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EvalTrace {
    /// Each host value read (`SYSTEM.GPU`, `PKG.home`, `ZOI.scope`), with
    /// what it was (`None`: nil). [`host_value`] gives a key's value now.
    pub inputs: BTreeMap<String, Option<String>>,
    /// Calls whose result can differ between two runs without anything
    /// recorded changing (`UTILS.FETCH.url`, `UTILS.FS.exists`, `IMPORT`,
    /// `print`, `os.time`): an evaluation that made one is never reused.
    pub volatile: BTreeSet<String>,
    /// The shared modules loaded with `REQUIRE`, each with the digest of the
    /// file it was loaded from (`None`: there was none).
    /// [`lua_util_digest`] gives a module's digest now.
    pub modules: BTreeMap<String, Option<String>>
}

impl EvalTrace {
    /// Every input the evaluation read besides its recipe, platform, version
    /// and shared modules, sorted: the recorded host values and the volatile
    /// calls. Empty for a recipe whose metadata depends on nothing else,
    /// which an index built on another host can therefore serve as is, where
    /// its [`Self::modules`] are the same.
    #[must_use]
    pub fn host_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .inputs
            .keys()
            .chain(self.volatile.iter())
            .cloned()
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// Whether the evaluation can be reused: it made no volatile call.
    #[must_use]
    pub fn is_reusable(&self) -> bool {
        self.volatile.is_empty()
    }
}

/// Whether every module in `modules` ([`EvalTrace::modules`]) is still the one
/// `REQUIRE` would load for the recipe at `package_file`.
#[must_use]
pub fn same_modules(
    package_file: &std::path::Path,
    modules: &BTreeMap<String, Option<String>>
) -> bool {
    modules
        .iter()
        .all(|(name, digest)| lua_util_digest(package_file, name) == *digest)
}

/// The digest of the shared module `name` that `REQUIRE` would load now for
/// the recipe at `package_file`; `None` when there is none.
#[must_use]
pub fn lua_util_digest(
    package_file: &std::path::Path,
    name: &str
) -> Option<String> {
    /// The digests of the modules, by path: most recipes load the same few.
    static DIGESTS: utils::FileCache<String> = utils::FileCache::new();
    let path = crate::api::lifecycle::resolve_lua_util(package_file, name)?;
    DIGESTS
        .get_or_load(&path, || {
            std::fs::read(&path).map(|code| zoi_core::hash::bytes_digest(&code))
        })
        .ok()
}

/// The trace of the evaluation running in a Lua state, shared with the
/// functions that record into it.
pub(crate) type SharedTrace = Rc<RefCell<EvalTrace>>;

/// What a host value is computed from, besides the host itself.
#[derive(Debug, Clone)]
pub struct HostContext<'a> {
    /// The recipe's path, as given to the parser.
    pub file_path: Option<&'a str>,
    /// The scope the recipe is evaluated for.
    pub scope: Option<zoi_core::types::Scope>
}

/// The `SYSTEM` keys a recipe can read besides `OS` and `ARCH`.
const SYSTEM_KEYS: &[&str] = &[
    "DISTRO",
    "DE",
    "SERVER",
    "DISTRO_VER",
    "KERNEL_VER",
    "INIT",
    "CPU",
    "GPU",
    "MANAGER"
];

/// The `PKG` keys that hold host paths.
const PKG_KEYS: &[&str] = &["home", "store", "template", "lua"];

/// The `LOCATION` keys that hold host paths in metadata mode.
const LOCATION_KEYS: &[&str] = &["PKGSTORE", "HOME", "TEMPLATE", "PKGLUADIR"];

/// The `ZOI.PATH` keys.
const ZOI_PATH_KEYS: &[&str] = &["user", "system"];

/// The recipe's path made absolute, as `PKG.lua` and `LOCATION.PKGLUADIR`
/// show it.
fn absolute_recipe_path(file_path: &str) -> std::path::PathBuf {
    std::fs::canonicalize(file_path)
        .unwrap_or_else(|_| std::path::Path::new(file_path).to_path_buf())
}

/// The user's store directory, as `PKG.store` and `LOCATION.PKGSTORE` show
/// it: only when there is a home directory.
///
/// # Errors
///
/// Returns an error when there is a home directory but no store directory
/// (setting up `LOCATION` fails then, as it always has).
fn user_store() -> Result<Option<String>, String> {
    if utils::get_user_home().is_none() {
        return Ok(None);
    }
    utils::get_store_base_dir(zoi_core::types::Scope::User)
        .map(|dir| Some(dir.to_string_lossy().to_string()))
        .map_err(|error| error.to_string())
}

/// The value a recorded host input has now, as the metadata environment
/// would show it (`None`: nil). `Err` for a key that is not a host value
/// this module knows, or one that cannot be determined.
///
/// # Errors
///
/// Returns an error for an unknown key or a value that cannot be computed.
pub fn host_value(
    key: &str,
    ctx: &HostContext
) -> Result<Option<String>, String> {
    let path = |p: std::path::PathBuf| Some(p.to_string_lossy().to_string());
    match key.split_once('.') {
        Some(("SYSTEM", name)) => Ok(match name {
            "DISTRO" => utils::get_linux_distribution(),
            "DE" => utils::get_desktop_environment(),
            "SERVER" => utils::get_display_server(),
            "DISTRO_VER" => utils::get_distro_version(),
            "KERNEL_VER" => utils::get_kernel_version(),
            "INIT" => utils::get_init_system(),
            "CPU" => utils::get_cpu_info(),
            "GPU" => utils::get_gpu_info(),
            "MANAGER" => zoi_core::config::native_package_manager(),
            _ => return Err(format!("unknown host value '{key}'"))
        }),
        Some(("ZOI", "scope")) => {
            Ok(ctx.scope.map(|s| format!("{s:?}").to_lowercase()))
        }
        Some(("ZOI", "PATH.user")) => {
            Ok(utils::get_user_data_dir().ok().and_then(path))
        }
        Some(("ZOI", "PATH.system")) => Ok(path(utils::get_system_bin_dir())),
        Some(("PKG", "home") | ("LOCATION", "HOME")) => {
            Ok(utils::get_user_home().and_then(path))
        }
        // Left out when it cannot be determined, unlike `LOCATION.PKGSTORE`.
        Some(("PKG", "store")) => Ok(user_store().ok().flatten()),
        Some(("PKG", "template") | ("LOCATION", "TEMPLATE")) => {
            Ok(std::env::current_dir().ok().and_then(path))
        }
        Some(("PKG", "lua")) => {
            Ok(ctx.file_path.map(absolute_recipe_path).and_then(path))
        }
        Some(("LOCATION", "PKGSTORE")) => user_store(),
        Some(("LOCATION", "PKGLUADIR")) => Ok(ctx.file_path.and_then(|p| {
            let abs = absolute_recipe_path(p);
            path(abs.parent().map_or_else(|| abs.clone(), Into::into))
        })),
        _ => Err(format!("unknown host value '{key}'"))
    }
}

/// Serves the keys `keys` of `table` through `__index`, recording each
/// read as `<prefix>.<key>` in `trace`. A value is computed on its first
/// read ([`host_value`]) unless `known` already holds it; a key the
/// script assigns itself is a plain field and no longer recorded.
///
/// # Errors
///
/// Returns an error if the metatable cannot be created or set.
fn record_reads(
    lua: &Lua,
    table: &Table,
    prefix: &'static str,
    keys: &'static [&'static str],
    known: BTreeMap<String, Option<String>>,
    trace: &SharedTrace,
    ctx: &HostContext
) -> Result<(), mlua::Error> {
    let trace = Rc::clone(trace);
    let file_path = ctx.file_path.map(str::to_string);
    let scope = ctx.scope;
    let index =
        lua.create_function(move |lua, (_t, key): (Table, Value)| {
            let Value::String(key) = key else {
                return Ok(Value::Nil);
            };
            let key = key.to_string_lossy();
            if !keys.contains(&key.as_str()) {
                return Ok(Value::Nil);
            }
            let full = format!("{prefix}.{key}");
            let recorded = trace.borrow().inputs.get(&full).cloned();
            let value = if let Some(value) = recorded {
                value
            } else {
                let value = match known.get(&full) {
                    Some(value) => value.clone(),
                    None => host_value(
                        &full,
                        &HostContext {
                            file_path: file_path.as_deref(),
                            scope
                        }
                    )
                    .map_err(mlua::Error::RuntimeError)?
                };
                trace.borrow_mut().inputs.insert(full, value.clone());
                value
            };
            value.map_or(Ok(Value::Nil), |v| {
                lua.create_string(v).map(Value::String)
            })
        })?;
    let metatable = lua.create_table()?;
    metatable.set("__index", index)?;
    table.set_metatable(Some(metatable))?;
    Ok(())
}

/// The host values of `keys` under `prefix`, computed now. Used for the
/// tables whose values were always computed while the environment was set
/// up, so a value that cannot be determined still fails the setup.
///
/// # Errors
///
/// Returns an error if a value cannot be determined.
fn eager_values(
    prefix: &str,
    keys: &[&str],
    ctx: &HostContext
) -> Result<BTreeMap<String, Option<String>>, mlua::Error> {
    keys.iter()
        .map(|key| {
            let full = format!("{prefix}.{key}");
            host_value(&full, ctx)
                .map(|value| (full, value))
                .map_err(mlua::Error::RuntimeError)
        })
        .collect()
}

/// Builds the metadata-mode `SYSTEM` table: `OS` and `ARCH` from
/// `platform`, every other key read through [`record_reads`] (and only
/// computed when read).
///
/// # Errors
///
/// Returns an error if the table cannot be created.
pub(crate) fn system_table(
    lua: &Lua,
    platform: &str,
    trace: &SharedTrace,
    ctx: &HostContext
) -> Result<Table, mlua::Error> {
    let table = lua.create_table()?;
    let mut parts = platform.split('-');
    table.set("OS", parts.next().unwrap_or_default())?;
    table.set("ARCH", parts.next().unwrap_or_default())?;
    record_reads(
        lua,
        &table,
        "SYSTEM",
        SYSTEM_KEYS,
        BTreeMap::new(),
        trace,
        ctx
    )?;
    Ok(table)
}

/// Makes the host paths of `PKG`, `LOCATION` and `ZOI.PATH` recorded
/// reads. Their values are computed now, as before, so a setup that
/// cannot determine one still fails.
///
/// # Errors
///
/// Returns an error if a value cannot be determined or a metatable cannot
/// be set.
pub(crate) fn record_path_tables(
    lua: &Lua,
    pkg: &Table,
    location: &Table,
    zoi_path: &Table,
    trace: &SharedTrace,
    ctx: &HostContext
) -> Result<(), mlua::Error> {
    let pkg_keys: &'static [&'static str] = if ctx.file_path.is_some() {
        PKG_KEYS
    } else {
        &["home", "store", "template"]
    };
    let location_keys: &'static [&'static str] = if ctx.file_path.is_some() {
        LOCATION_KEYS
    } else {
        &["PKGSTORE", "HOME", "TEMPLATE"]
    };
    for (table, prefix, keys) in [
        (pkg, "PKG", pkg_keys),
        (location, "LOCATION", location_keys),
        (zoi_path, "ZOI.PATH", ZOI_PATH_KEYS)
    ] {
        let known = eager_values(prefix, keys, ctx)?;
        record_reads(lua, table, prefix, keys, known, trace, ctx)?;
    }
    Ok(())
}

/// Makes `ZOI.scope` a recorded read.
///
/// # Errors
///
/// Returns an error if the metatable cannot be set.
pub(crate) fn record_scope(
    lua: &Lua,
    zoi: &Table,
    trace: &SharedTrace,
    ctx: &HostContext
) -> Result<(), mlua::Error> {
    let known = eager_values("ZOI", &["scope"], ctx)?;
    record_reads(lua, zoi, "ZOI", &["scope"], known, trace, ctx)
}

/// Replaces the function `table[field]` by one that records `label` as a
/// volatile call in `trace`, then calls it.
///
/// # Errors
///
/// Returns an error if the wrapper cannot be created or set.
fn mark_volatile(
    lua: &Lua,
    table: &Table,
    field: &str,
    label: String,
    trace: &SharedTrace
) -> Result<(), mlua::Error> {
    let Ok(function) = table.raw_get::<mlua::Function>(field) else {
        return Ok(());
    };
    let trace = Rc::clone(trace);
    let wrapper = lua.create_function(move |_, args: mlua::MultiValue| {
        trace.borrow_mut().volatile.insert(label.clone());
        function.call::<mlua::MultiValue>(args)
    })?;
    table.raw_set(field, wrapper)
}

/// `UTILS.PARSE` functions that only read their arguments.
const PURE_PARSE_FUNCTIONS: &[&str] = &["json", "yaml", "toml"];

/// Global functions whose result depends on more than their arguments.
const VOLATILE_GLOBALS: &[&str] = &[
    "verifyHash",
    "verifySignature",
    "IMPORT",
    "INCLUDE",
    "print"
];

/// Records every call that reads the host, the network or the clock as
/// volatile: the `UTILS` helpers (except the pure parsers), the hash and
/// signature checks, `IMPORT`/`INCLUDE`, `print` (an evaluation that prints
/// must print again) and `os`/`math.random`. (`REQUIRE` records the modules it
/// loads itself, see [`EvalTrace::modules`].)
///
/// # Errors
///
/// Returns an error if a wrapper cannot be installed.
pub(crate) fn record_volatile_calls(
    lua: &Lua,
    trace: &SharedTrace
) -> Result<(), mlua::Error> {
    let globals = lua.globals();
    if let Ok(utils_table) = globals.get::<Table>("UTILS") {
        let entries: Vec<(String, Value)> = utils_table
            .pairs::<String, Value>()
            .filter_map(Result::ok)
            .collect();
        for (name, value) in entries {
            match value {
                Value::Function(_) => mark_volatile(
                    lua,
                    &utils_table,
                    &name,
                    format!("UTILS.{name}"),
                    trace
                )?,
                Value::Table(inner) => {
                    let fields: Vec<String> = inner
                        .pairs::<String, Value>()
                        .filter_map(Result::ok)
                        .filter(|(_, v)| matches!(v, Value::Function(_)))
                        .map(|(k, _)| k)
                        .collect();
                    for field in fields {
                        if name == "PARSE"
                            && PURE_PARSE_FUNCTIONS.contains(&field.as_str())
                        {
                            continue;
                        }
                        mark_volatile(
                            lua,
                            &inner,
                            &field,
                            format!("UTILS.{name}.{field}"),
                            trace
                        )?;
                    }
                }
                _ => {}
            }
        }
    }
    for name in VOLATILE_GLOBALS {
        mark_volatile(lua, &globals, name, (*name).to_string(), trace)?;
    }
    if let Ok(os) = globals.get::<Table>("os") {
        let fields: Vec<String> = os
            .pairs::<String, Value>()
            .filter_map(Result::ok)
            .filter(|(_, v)| matches!(v, Value::Function(_)))
            .map(|(k, _)| k)
            .collect();
        for field in fields {
            let label = format!("os.{field}");
            mark_volatile(lua, &os, &field, label, trace)?;
        }
    }
    if let Ok(math) = globals.get::<Table>("math") {
        for field in ["random", "randomseed"] {
            let label = format!("math.{field}");
            mark_volatile(lua, &math, field, label, trace)?;
        }
    }
    Ok(())
}
