//! Plugin management system for Zoi.
//!
//! This crate provides the `PluginManager` which handles loading and executing
//! Lua plugins that extend Zoi's functionality. It also includes support for
//! extensions that can modify registry configurations.

/// Registry extension management.
pub mod extension;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;
use comfy_table::Table as ComfyTable;
use comfy_table::presets::UTF8_FULL;
use dialoguer::theme::ColorfulTheme;
use dialoguer::{Confirm, Select};
use mlua::{Function, Lua, LuaSerdeExt, Table, Value};
use zoi_core::{types, utils};
use zoi_project as project;
use zoi_resolver::{local, resolve};

/// Key used in the Lua globals to store environment variable overrides.
const PLUGIN_ENV_OVERRIDES_KEY: &str = "__ZOI_ENV_OVERRIDES";

/// Orchestrates Zoi's extensibility via global Lua plugins.
///
/// Plugins allow users to customize Zoi's behavior by:
/// - Registering new subcommands (`zoi.register_command`).
/// - Intercepting lifecycle events (`zoi.on_post_install`, etc.).
/// - Overriding tool versions at runtime (shim resolution).
///
/// Plugins are stored in Zoi's user data directory and are verified against
/// a `trusted_hashes.json` database to prevent unauthorized execution.
pub struct PluginManager {
    /// The initialized mlua Lua Virtual Machine.
    pub lua: Lua
}

impl PluginManager {
    /// Initializes a new `PluginManager` and sets up the global Lua API.
    ///
    /// This injects the entire `zoi.*` API surface into the Lua environment,
    /// enabling plugins to interact with the filesystem, HTTP, archives,
    /// the UI, and the hook registry.
    ///
    /// # Errors
    ///
    /// Returns an error if the Lua VM cannot be initialized or if the `zoi` API
    /// fails to be injected.
    pub fn new() -> Result<Self> {
        let lua = Lua::new();
        let manager = Self { lua };
        manager.setup_api()?;
        Ok(manager)
    }

    /// Sets up the global `zoi` API in the Lua environment.
    fn setup_api(&self) -> Result<()> {
        let zoi = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;

        self.lua
            .globals()
            .set(
                "__ZOI_COMMANDS",
                self.lua
                    .create_table()
                    .map_err(|e| anyhow!(e.to_string()))?
            )
            .map_err(|e| anyhow!(e.to_string()))?;
        self.lua
            .globals()
            .set(
                "__ZOI_COMMAND_HELP",
                self.lua
                    .create_table()
                    .map_err(|e| anyhow!(e.to_string()))?
            )
            .map_err(|e| anyhow!(e.to_string()))?;

        let register_command = self
            .lua
            .create_function(|lua, arg: Value| {
                let registry: Table = lua.globals().get("__ZOI_COMMANDS")?;
                let help_registry: Table =
                    lua.globals().get("__ZOI_COMMAND_HELP")?;
                match arg {
                    Value::Table(t) => {
                        let name: String = t.get("name")?;
                        let desc: String = t
                            .get("description")
                            .unwrap_or_else(|_| String::new());
                        let callback: Function = t.get("callback")?;
                        registry.set(name.clone(), callback)?;
                        help_registry.set(name, desc)?;
                    }
                    _ => {
                        return Err(mlua::Error::RuntimeError(
                            "Invalid argument to register_command. Expected a \
                             table {name, description, callback}"
                                .to_string()
                        ));
                    }
                }
                Ok(())
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("register_command", register_command)
            .map_err(|e| anyhow!(e.to_string()))?;

        let register_command_simple = self
            .lua
            .create_function(|lua, (name, callback): (String, Function)| {
                let registry: Table = lua.globals().get("__ZOI_COMMANDS")?;
                registry.set(name, callback)?;
                Ok(())
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("register_command_simple", register_command_simple)
            .map_err(|e| anyhow!(e.to_string()))?;

        self.lua
            .globals()
            .set(
                "__ZOI_HOOKS",
                self.lua
                    .create_table()
                    .map_err(|e| anyhow!(e.to_string()))?
            )
            .map_err(|e| anyhow!(e.to_string()))?;
        self.lua
            .globals()
            .set(
                PLUGIN_ENV_OVERRIDES_KEY,
                self.lua
                    .create_table()
                    .map_err(|e| anyhow!(e.to_string()))?
            )
            .map_err(|e| anyhow!(e.to_string()))?;
        let hooks = [
            "on_pre_install",
            "on_post_install",
            "on_pre_uninstall",
            "on_post_uninstall",
            "on_pre_sync",
            "on_post_sync",
            "on_rollback",
            "on_pre_create",
            "on_post_create",
            "on_pre_extension_add",
            "on_post_extension_add",
            "on_pre_extension_remove",
            "on_post_extension_remove",
            "on_resolve_shim_version",
            "on_project_install"
        ];
        for hook in hooks {
            let hook_name = hook.to_string();
            let register_hook = self
                .lua
                .create_function(move |lua, callback: Function| {
                    let registry: Table = lua.globals().get("__ZOI_HOOKS")?;
                    let hook_list: Table =
                        if let Ok(t) = registry.get(hook_name.as_str()) {
                            t
                        } else {
                            let t = lua.create_table()?;
                            registry.set(hook_name.as_str(), t.clone())?;
                            t
                        };
                    hook_list.push(callback)?;
                    Ok(())
                })
                .map_err(|e| anyhow!(e.to_string()))?;
            zoi.set(hook, register_hook)
                .map_err(|e| anyhow!(e.to_string()))?;
        }

        let set_data = self
            .lua
            .create_function(|_, (key, value): (String, Value)| {
                let mut state = read_plugin_state().unwrap_or_default();
                let json_val: serde_json::Value = match value {
                    Value::String(s) => {
                        serde_json::Value::String(s.to_str()?.to_string())
                    }
                    Value::Integer(i) => serde_json::Value::Number(i.into()),
                    Value::Number(n) => {
                        let Some(num) = serde_json::Number::from_f64(n) else {
                            return Err(mlua::Error::RuntimeError(
                                "Non-finite numbers are not supported for \
                                 set_data"
                                    .to_string()
                            ));
                        };
                        serde_json::Value::Number(num)
                    }
                    Value::Boolean(b) => serde_json::Value::Bool(b),
                    _ => {
                        return Err(mlua::Error::RuntimeError(
                            "Unsupported value type for set_data".to_string()
                        ));
                    }
                };
                state.insert(key, json_val);
                write_plugin_state(&state)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                Ok(())
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("set_data", set_data)
            .map_err(|e| anyhow!(e.to_string()))?;

        let get_data = self
            .lua
            .create_function(|lua, key: String| {
                let state = read_plugin_state().unwrap_or_default();
                if let Some(val) = state.get(&key) {
                    lua.to_value(val)
                } else {
                    Ok(Value::Nil)
                }
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("get_data", get_data)
            .map_err(|e| anyhow!(e.to_string()))?;

        let list_installed = self
            .lua
            .create_function(|lua, ()| {
                let installed = local::get_installed_packages()
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                lua.to_value(&installed)
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("list_installed", list_installed)
            .map_err(|e| anyhow!(e.to_string()))?;

        let get_package = self
            .lua
            .create_function(|lua, name: String| {
                let (pkg, _, _, _, _, _, _) =
                    resolve::resolve_package_and_version(
                        &name, None, true, false
                    )
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                lua.to_value(&pkg)
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("get_package", get_package)
            .map_err(|e| anyhow!(e.to_string()))?;

        if let Ok(config) = project::config::load() {
            let project_table = self
                .lua
                .create_table()
                .map_err(|e| anyhow!(e.to_string()))?;
            project_table
                .set("name", config.name)
                .map_err(|e| anyhow!(e.to_string()))?;
            project_table
                .set("packages", config.pkgs)
                .map_err(|e| anyhow!(e.to_string()))?;
            zoi.set("project", project_table)
                .map_err(|e| anyhow!(e.to_string()))?;
        }

        let ui = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        let ui_print = self
            .lua
            .create_function(|_, (text, color): (String, Option<String>)| {
                let colored_text = match color.as_deref() {
                    Some("red") => text.red(),
                    Some("green") => text.green(),
                    Some("yellow") => text.yellow(),
                    Some("blue") => text.blue(),
                    Some("cyan") => text.cyan(),
                    Some("magenta") => text.magenta(),
                    _ => text.normal()
                };
                println!("{colored_text}");
                Ok(())
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        ui.set("print", ui_print)
            .map_err(|e| anyhow!(e.to_string()))?;

        let ui_confirm = self
            .lua
            .create_function(|_, prompt: String| {
                Ok(Confirm::with_theme(&ColorfulTheme::default())
                    .with_prompt(prompt)
                    .interact()
                    .unwrap_or(false))
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        ui.set("confirm", ui_confirm)
            .map_err(|e| anyhow!(e.to_string()))?;

        let ui_select = self
            .lua
            .create_function(|_, (prompt, options): (String, Vec<String>)| {
                let selection = Select::with_theme(&ColorfulTheme::default())
                    .with_prompt(prompt)
                    .items(&options)
                    .default(0)
                    .interact_opt()
                    .unwrap_or(None);
                Ok(selection.map(|s| s + 1))
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        ui.set("select", ui_select)
            .map_err(|e| anyhow!(e.to_string()))?;

        let ui_table = self
            .lua
            .create_function(
                |_, (headers, rows): (Vec<String>, Vec<Vec<String>>)| {
                    let mut table = ComfyTable::new();
                    table.load_style(UTF8_FULL).set_header(headers);
                    for row in rows {
                        table.add_row(row);
                    }
                    println!("{table}");
                    Ok(())
                }
            )
            .map_err(|e| anyhow!(e.to_string()))?;
        ui.set("table", ui_table)
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("ui", ui).map_err(|e| anyhow!(e.to_string()))?;

        let system = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        let platform = utils::get_platform()
            .unwrap_or_else(|_| "unknown-unknown".to_string());
        let parts: Vec<&str> = platform.split('-').collect();
        system
            .set("os", parts.first().unwrap_or(&"unknown").to_string())
            .map_err(|e| anyhow!(e.to_string()))?;
        system
            .set("arch", parts.get(1).unwrap_or(&"unknown").to_string())
            .map_err(|e| anyhow!(e.to_string()))?;
        if let Some(distro) = utils::get_linux_distribution() {
            system
                .set("distro", distro)
                .map_err(|e| anyhow!(e.to_string()))?;
        }
        if let Some(dv) = utils::get_distro_version() {
            system
                .set("distro_ver", dv)
                .map_err(|e| anyhow!(e.to_string()))?;
        }

        zoi.set("system", system)
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("version", env!("CARGO_PKG_VERSION"))
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("scope", "user") // Default
            .map_err(|e| anyhow!(e.to_string()))?;

        let shell = self
            .lua
            .create_function(|lua, cmd: String| {
                let env_overrides: Table = lua
                    .globals()
                    .get(PLUGIN_ENV_OVERRIDES_KEY)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;

                let mut command = if cfg!(target_os = "windows") {
                    let mut c = std::process::Command::new("pwsh");
                    c.arg("-Command").arg(&cmd);
                    c
                } else {
                    let mut c = std::process::Command::new("bash");
                    c.arg("-c").arg(&cmd);
                    c
                };

                for pair in env_overrides.pairs::<String, String>() {
                    let (key, value) = pair.map_err(|e| {
                        mlua::Error::RuntimeError(e.to_string())
                    })?;
                    command.env(key, value);
                }

                if let Ok(zoi_table) = lua.globals().get::<Table>("zoi")
                    && let Ok(scope_str) = zoi_table.get::<String>("scope")
                {
                    command.env("ZOI_SCOPE", scope_str);
                }

                let status = command.status();
                match status {
                    Ok(s) => Ok(s.code().unwrap_or(i32::from(!s.success()))),
                    Err(e) => Err(mlua::Error::RuntimeError(e.to_string()))
                }
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("sh", shell).map_err(|e| anyhow!(e.to_string()))?;

        let fs_table = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        let fs_read = self
            .lua
            .create_function(
                |_, path: String| Ok(fs::read_to_string(path).ok())
            )
            .map_err(|e| anyhow!(e.to_string()))?;
        fs_table
            .set("read", fs_read)
            .map_err(|e| anyhow!(e.to_string()))?;

        let fs_write = self
            .lua
            .create_function(|_, (path, content): (String, String)| {
                Ok(fs::write(path, content).is_ok())
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        fs_table
            .set("write", fs_write)
            .map_err(|e| anyhow!(e.to_string()))?;

        let fs_exists = self
            .lua
            .create_function(|_, path: String| Ok(PathBuf::from(path).exists()))
            .map_err(|e| anyhow!(e.to_string()))?;
        fs_table
            .set("exists", fs_exists)
            .map_err(|e| anyhow!(e.to_string()))?;

        let fs_list = self
            .lua
            .create_function(|lua, path: String| {
                let mut entries = Vec::new();
                if let Ok(read_dir) = fs::read_dir(path) {
                    for entry in read_dir.flatten() {
                        entries.push(
                            entry.file_name().to_string_lossy().to_string()
                        );
                    }
                }
                lua.to_value(&entries)
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        fs_table
            .set("list", fs_list)
            .map_err(|e| anyhow!(e.to_string()))?;

        let fs_delete = self
            .lua
            .create_function(|_, path: String| {
                let p = PathBuf::from(path);
                if p.is_dir() {
                    Ok(fs::remove_dir_all(p).is_ok())
                } else {
                    Ok(fs::remove_file(p).is_ok())
                }
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        fs_table
            .set("delete", fs_delete)
            .map_err(|e| anyhow!(e.to_string()))?;

        let fs_symlink = self
            .lua
            .create_function(
                |_, (target, link, is_dir): (String, String, bool)| {
                    let target_path = PathBuf::from(target);
                    let link_path = PathBuf::from(link);
                    if is_dir {
                        Ok(utils::symlink_dir(&target_path, &link_path).is_ok())
                    } else {
                        Ok(utils::symlink_file(&target_path, &link_path)
                            .is_ok())
                    }
                }
            )
            .map_err(|e| anyhow!(e.to_string()))?;
        fs_table
            .set("symlink", fs_symlink)
            .map_err(|e| anyhow!(e.to_string()))?;

        let fs_copy = self
            .lua
            .create_function(|_, (src, dest): (String, String)| {
                let src_path = Path::new(&src);
                let dest_path = Path::new(&dest);
                if src_path.is_dir() {
                    Ok(utils::copy_dir_all(src_path, dest_path).is_ok())
                } else {
                    Ok(fs::copy(src_path, dest_path).is_ok())
                }
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        fs_table
            .set("copy", fs_copy)
            .map_err(|e| anyhow!(e.to_string()))?;

        zoi.set("fs", fs_table)
            .map_err(|e| anyhow!(e.to_string()))?;

        let archive_table = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        let archive_extract = self
            .lua
            .create_function(
                |_, (source, dest, strip): (String, String, Option<usize>)| {
                    fn safe_stripped_relative_path(
                        path: &Path,
                        strip: usize
                    ) -> Result<Option<PathBuf>, std::io::Error>
                    {
                        let mut sanitized = PathBuf::new();
                        let mut has_component = false;
                        for component in path.components().skip(strip) {
                            match component {
                                std::path::Component::Normal(part) => {
                                    sanitized.push(part);
                                    has_component = true;
                                }
                                std::path::Component::CurDir => {}
                                _ => {
                                    return Err(std::io::Error::new(
                                        std::io::ErrorKind::InvalidInput,
                                        format!(
                                            "Archive entry escapes \
                                             destination: {}",
                                            path.display()
                                        )
                                    ));
                                }
                            }
                        }
                        if has_component {
                            Ok(Some(sanitized))
                        } else {
                            Ok(None)
                        }
                    }

                    fn unpack_with_strip<R: std::io::Read>(
                        mut archive: tar::Archive<R>,
                        dest: &Path,
                        strip: usize
                    ) -> Result<(), std::io::Error> {
                        for entry in archive.entries()? {
                            let mut entry = entry?;
                            let path = entry.path()?.to_path_buf();
                            let Some(stripped_path) =
                                safe_stripped_relative_path(&path, strip)?
                            else {
                                continue;
                            };
                            entry.unpack(dest.join(stripped_path))?;
                        }
                        Ok(())
                    }

                    let src_path = Path::new(&source);
                    let dest_path = Path::new(&dest);

                    if !dest_path.exists() {
                        let _ = fs::create_dir_all(dest_path);
                    }

                    let file = fs::File::open(src_path).map_err(|e| {
                        mlua::Error::RuntimeError(e.to_string())
                    })?;
                    let archive_path_str = source.to_lowercase();

                    let strip_val = strip.unwrap_or(0);

                    if std::path::Path::new(&archive_path_str)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
                    {
                        let mut archive =
                            zip::ZipArchive::new(file).map_err(|e| {
                                mlua::Error::RuntimeError(e.to_string())
                            })?;
                        if strip_val > 0 {
                            for i in 0..archive.len() {
                                let mut file =
                                    archive.by_index(i).map_err(|e| {
                                        mlua::Error::RuntimeError(e.to_string())
                                    })?;
                                let path = PathBuf::from(
                                    // Since zip 9.0 reading an entry name is
                                    // fallible, because it is decoded
                                    // according to the entry's encoding flags.
                                    file.name()
                                        .map_err(|e| {
                                            mlua::Error::RuntimeError(
                                                e.to_string()
                                            )
                                        })?
                                        .into_owned()
                                );
                                let Some(stripped_path) =
                                    safe_stripped_relative_path(
                                        &path, strip_val
                                    )
                                    .map_err(|e| {
                                        mlua::Error::RuntimeError(e.to_string())
                                    })?
                                else {
                                    continue;
                                };
                                let out_path = dest_path.join(stripped_path);
                                if file.is_dir() {
                                    fs::create_dir_all(&out_path).map_err(
                                        |e| {
                                            mlua::Error::RuntimeError(
                                                e.to_string()
                                            )
                                        }
                                    )?;
                                } else {
                                    if let Some(p) = out_path.parent() {
                                        fs::create_dir_all(p).map_err(|e| {
                                            mlua::Error::RuntimeError(
                                                e.to_string()
                                            )
                                        })?;
                                    }
                                    let mut outfile = fs::File::create(
                                        &out_path
                                    )
                                    .map_err(|e| {
                                        mlua::Error::RuntimeError(e.to_string())
                                    })?;
                                    std::io::copy(&mut file, &mut outfile)
                                        .map_err(|e| {
                                            mlua::Error::RuntimeError(
                                                e.to_string()
                                            )
                                        })?;
                                }
                            }
                        } else {
                            archive.extract(dest_path).map_err(|e| {
                                mlua::Error::RuntimeError(e.to_string())
                            })?;
                        }
                    } else if archive_path_str.ends_with(".tar.gz")
                        || std::path::Path::new(&archive_path_str)
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("tgz"))
                    {
                        let tar_gz = flate2::read::GzDecoder::new(file);
                        let archive = tar::Archive::new(tar_gz);
                        if strip_val > 0 {
                            unpack_with_strip(archive, dest_path, strip_val)
                                .map_err(|e| {
                                    mlua::Error::RuntimeError(e.to_string())
                                })?;
                        } else {
                            let mut archive = archive;
                            archive.unpack(dest_path).map_err(|e| {
                                mlua::Error::RuntimeError(e.to_string())
                            })?;
                        }
                    } else if archive_path_str.ends_with(".tar.zst") {
                        let tar_zst = zstd::stream::read::Decoder::new(file)
                            .map_err(|e| {
                                mlua::Error::RuntimeError(e.to_string())
                            })?;
                        let archive = tar::Archive::new(tar_zst);
                        if strip_val > 0 {
                            unpack_with_strip(archive, dest_path, strip_val)
                                .map_err(|e| {
                                    mlua::Error::RuntimeError(e.to_string())
                                })?;
                        } else {
                            let mut archive = archive;
                            archive.unpack(dest_path).map_err(|e| {
                                mlua::Error::RuntimeError(e.to_string())
                            })?;
                        }
                    } else if archive_path_str.ends_with(".tar.xz") {
                        let tar_xz = liblzma::read::XzDecoder::new(file);
                        let archive = tar::Archive::new(tar_xz);
                        if strip_val > 0 {
                            unpack_with_strip(archive, dest_path, strip_val)
                                .map_err(|e| {
                                    mlua::Error::RuntimeError(e.to_string())
                                })?;
                        } else {
                            let mut archive = archive;
                            archive.unpack(dest_path).map_err(|e| {
                                mlua::Error::RuntimeError(e.to_string())
                            })?;
                        }
                    } else {
                        return Err(mlua::Error::RuntimeError(format!(
                            "Unsupported archive format: {source}"
                        )));
                    }
                    Ok(true)
                }
            )
            .map_err(|e| anyhow!(e.to_string()))?;
        archive_table
            .set("extract", archive_extract)
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("archive", archive_table)
            .map_err(|e| anyhow!(e.to_string()))?;

        let http_table = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        let http_get = self
            .lua
            .create_function(|_, url: String| {
                // Offline, plugins get the answer a failed request gives.
                if zoi_core::offline::is_offline() {
                    return Ok(None);
                }
                let client = reqwest::blocking::Client::builder()
                    .user_agent("zoi-plugin")
                    .build()
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                match client.get(&url).send() {
                    Ok(resp) => Ok(resp.text().ok()),
                    Err(_) => Ok(None)
                }
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        http_table
            .set("get", http_get)
            .map_err(|e| anyhow!(e.to_string()))?;

        let http_download = self
            .lua
            .create_function(|_, (url, dest): (String, String)| {
                // Documented to return `false` on any failure, like the
                // other HTTP functions return `nil`, rather than raise.
                if zoi_core::offline::is_offline() {
                    return Ok(false);
                }
                let Ok(mut response) = reqwest::blocking::get(&url) else {
                    return Ok(false);
                };
                if !response.status().is_success() {
                    return Ok(false);
                }
                let Ok(mut dest_file) = fs::File::create(&dest) else {
                    return Ok(false);
                };
                if std::io::copy(&mut response, &mut dest_file).is_err() {
                    drop(dest_file);
                    let _ = fs::remove_file(&dest);
                    return Ok(false);
                }
                Ok(true)
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        http_table
            .set("download", http_download)
            .map_err(|e| anyhow!(e.to_string()))?;

        let http_post = self
            .lua
            .create_function(|_, (url, body): (String, String)| {
                if zoi_core::offline::is_offline() {
                    return Ok(None);
                }
                let client = reqwest::blocking::Client::builder()
                    .user_agent("zoi-plugin")
                    .build()
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                match client.post(&url).body(body).send() {
                    Ok(resp) => Ok(resp.text().ok()),
                    Err(_) => Ok(None)
                }
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        http_table
            .set("post", http_post)
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("http", http_table)
            .map_err(|e| anyhow!(e.to_string()))?;

        let json_table = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        let json_parse = self
            .lua
            .create_function(|lua, json_str: String| {
                // Invalid JSON gives `nil`, as documented, not an error.
                match serde_json::from_str::<serde_json::Value>(&json_str) {
                    Ok(parsed) => lua.to_value(&parsed),
                    Err(_) => Ok(Value::Nil)
                }
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        json_table
            .set("parse", json_parse)
            .map_err(|e| anyhow!(e.to_string()))?;

        let json_stringify = self
            .lua
            .create_function(|lua, value: Value| {
                // A value JSON cannot represent gives `nil`, as documented.
                Ok(lua
                    .from_value::<serde_json::Value>(value)
                    .ok()
                    .and_then(|json_val| serde_json::to_string(&json_val).ok()))
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        json_table
            .set("stringify", json_stringify)
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("json", json_table)
            .map_err(|e| anyhow!(e.to_string()))?;

        let env_table = self
            .lua
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        let env_get = self
            .lua
            .create_function(|lua, name: String| {
                let env_overrides: Table = lua
                    .globals()
                    .get(PLUGIN_ENV_OVERRIDES_KEY)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;

                if let Some(value) = env_overrides
                    .get::<Option<String>>(name.as_str())
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?
                {
                    return Ok(Some(value));
                }

                Ok(std::env::var(name).ok())
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        env_table
            .set("get", env_get)
            .map_err(|e| anyhow!(e.to_string()))?;

        let env_set = self
            .lua
            .create_function(|lua, (name, value): (String, String)| {
                let env_overrides: Table = lua
                    .globals()
                    .get(PLUGIN_ENV_OVERRIDES_KEY)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                env_overrides
                    .set(name, value)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                Ok(())
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        env_table
            .set("set", env_set)
            .map_err(|e| anyhow!(e.to_string()))?;
        zoi.set("env", env_table)
            .map_err(|e| anyhow!(e.to_string()))?;

        self.lua
            .globals()
            .set("zoi", zoi)
            .map_err(|e| anyhow!(e.to_string()))?;

        let plugin_dir = get_plugin_dir()?;
        let import_fn = self
            .lua
            .create_function(move |lua, file_name: String| {
                // `IMPORT` is documented as "load a file that sits next to
                // the plugin", but a plain `join` also accepts an absolute
                // path or `../` segments, which would let a plugin read any
                // file on the host. `safe_join` enforces the boundary.
                let path = zoi_core::utils::safe_join(
                    &plugin_dir,
                    Path::new(&file_name)
                )
                .map_err(|e| {
                    mlua::Error::RuntimeError(format!(
                        "Invalid import path '{file_name}': {e}"
                    ))
                })?;
                if !path.exists() {
                    return Err(mlua::Error::RuntimeError(format!(
                        "File not found: {}",
                        path.display()
                    )));
                }
                let content = fs::read_to_string(&path)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
                    match ext {
                        "json" => {
                            let val: serde_json::Value = serde_json::from_str(
                                &content
                            )
                            .map_err(|e| {
                                mlua::Error::RuntimeError(e.to_string())
                            })?;
                            return lua.to_value(&val);
                        }
                        _ => return lua.to_value(&content)
                    }
                }
                lua.to_value(&content)
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        self.lua
            .globals()
            .set("IMPORT", import_fn)
            .map_err(|e| anyhow!(e.to_string()))?;

        Ok(())
    }

    /// Sets the operational scope for plugins.
    ///
    /// # Errors
    ///
    /// Returns an error if the `zoi` global table cannot be accessed or if the
    /// scope cannot be set.
    pub fn set_context(&self, scope: types::Scope) -> Result<()> {
        let zoi: Table = self
            .lua
            .globals()
            .get("zoi")
            .map_err(|e| anyhow!(e.to_string()))?;
        let scope_str = format!("{scope:?}").to_lowercase();
        zoi.set("scope", scope_str)
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(())
    }

    /// Loads and executes all trusted Lua plugins from the plugin directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the plugin directory cannot be read, if a plugin
    /// script cannot be loaded, or if a plugin execution fails.
    pub fn load_all(&self, yes: bool) -> Result<()> {
        let plugin_dir = get_plugin_dir()?;
        if !plugin_dir.exists() {
            return Ok(());
        }
        let mut plugin_paths = Vec::new();
        for entry in fs::read_dir(plugin_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("lua") {
                plugin_paths.push(path);
            }
        }
        plugin_paths.sort();

        let trusted_path = get_plugin_dir()?.join("trusted_hashes.json");
        let mut trusted: HashMap<String, String> = if trusted_path.exists() {
            let content = fs::read_to_string(&trusted_path)?;
            serde_json::from_str(&content).unwrap_or_default()
        } else {
            HashMap::new()
        };
        let mut trusted_changed = false;
        let mut errors = Vec::new();

        for path in plugin_paths {
            let script = fs::read_to_string(&path)?;

            let hash = zoi_core::hash::calculate_string_hash(
                &script,
                zoi_core::hash::DEFAULT_ALGORITHM
            );

            let plugin_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();

            let known_hash = trusted.get(&plugin_name);
            let is_trusted = known_hash.is_some_and(|known| {
                zoi_core::hash::bytes_match_hex(script.as_bytes(), known)
            });
            // Trust recorded as SHA-256 by an earlier version: keep it and
            // record the SHA-512 from now on.
            if is_trusted && known_hash != Some(&hash) {
                trusted.insert(plugin_name.clone(), hash.clone());
                trusted_changed = true;
            }

            // The name as printed: control characters (a terminal escape
            // sequence in a file name, say) are shown escaped.
            let shown_name = plugin_name.escape_debug().to_string();
            if !is_trusted {
                // Warnings go to stderr: stdout can be what a script (or the
                // shell hook) reads.
                if yes {
                    eprintln!(
                        "\n{}: Skipping untrusted plugin: {}. Run Zoi \
                         interactively to trust it.",
                        "Warning".yellow().bold(),
                        shown_name.cyan()
                    );

                    continue;
                }

                eprintln!(
                    "\n{}: Untrusted plugin detected: {}",
                    "SECURITY WARNING".yellow().bold(),
                    shown_name.cyan()
                );
                eprintln!(
                    "Plugins can execute arbitrary commands and modify your \
                     system."
                );
                if ask_trust("Do you trust this plugin and want to execute it?")
                {
                    trusted.insert(plugin_name.clone(), hash);
                    trusted_changed = true;
                } else {
                    eprintln!("Skipping untrusted plugin: {shown_name}");
                    continue;
                }
            }

            let script_wrapper = format!(
                "local old_reg = zoi.register_command; zoi.register_command = \
                 function(a, b) if type(a) == 'string' then \
                 zoi.register_command_simple(a, b) else old_reg(a) end end; \
                 {script}"
            );
            // Named after the plugin's file, so an error points at the
            // plugin's own line (the wrapper above adds no line).
            if let Err(e) = self
                .lua
                .load(&script_wrapper)
                .set_name(format!("@{}", path.display()))
                .exec()
            {
                // The first line names the plugin's file and line; the
                // traceback after it only repeats them.
                let message = e.to_string();
                let first = message.lines().next().unwrap_or_default();
                errors.push(format!("{}: {first}", path.display()));
            }
        }

        // Saved even when a plugin failed to load: the user's answer still
        // stands, and they would otherwise be asked again on every run.
        if trusted_changed {
            let content = serde_json::to_string_pretty(&trusted)?;
            fs::write(trusted_path, content)?;
        }

        if !errors.is_empty() {
            return Err(anyhow!("Plugin error in {}", errors.join("\n")));
        }

        Ok(())
    }

    /// Triggers a lifecycle hook, executing all registered callbacks.
    ///
    /// # Errors
    ///
    /// Returns an error if the hook registry cannot be accessed or if any
    /// callback execution fails.
    pub fn trigger_hook(
        &self,
        hook_name: &str,
        arg: Option<&Value>
    ) -> Result<()> {
        let registry: Table = self
            .lua
            .globals()
            .get("__ZOI_HOOKS")
            .map_err(|e| anyhow!(e.to_string()))?;
        if let Ok(hook_list) = registry.get::<Table>(hook_name) {
            for callback in hook_list.sequence_values::<Function>() {
                let callback = callback.map_err(|e| anyhow!(e.to_string()))?;
                if let Some(a) = arg {
                    callback
                        .call::<()>(a.clone())
                        .map_err(|e| anyhow!(e.to_string()))?;
                } else {
                    callback
                        .call::<()>(())
                        .map_err(|e| anyhow!(e.to_string()))?;
                }
            }
        }
        Ok(())
    }

    /// Triggers a lifecycle hook but ignores errors, printing a warning
    /// instead.
    pub fn trigger_hook_nonfatal(&self, hook_name: &str, arg: Option<&Value>) {
        if let Err(error) = self.trigger_hook(hook_name, arg) {
            eprintln!(
                "Warning: hook '{hook_name}' failed after the operation \
                 completed: {error}"
            );
        }
    }

    /// Triggers the shim version resolution hook.
    ///
    /// # Errors
    ///
    /// Returns an error if the hook registry cannot be accessed or if any
    /// callback execution fails.
    pub fn trigger_resolve_shim_version(
        &self,
        bin_name: &str
    ) -> Result<Option<String>> {
        let registry: Table = self
            .lua
            .globals()
            .get("__ZOI_HOOKS")
            .map_err(|e| anyhow!(e.to_string()))?;

        if let Ok(hook_list) = registry.get::<Table>("on_resolve_shim_version")
        {
            for callback in hook_list.sequence_values::<Function>() {
                let callback = callback.map_err(|e| anyhow!(e.to_string()))?;
                let result: Option<String> = callback
                    .call(bin_name)
                    .map_err(|e| anyhow!(e.to_string()))?;
                if result.is_some() {
                    return Ok(result);
                }
            }
        }
        Ok(None)
    }

    /// Triggers the project installation hook.
    ///
    /// # Errors
    ///
    /// Returns an error if the hook registry cannot be accessed or if any
    /// callback execution fails.
    pub fn trigger_project_install_hook(&self) -> Result<bool> {
        let registry: Table = self
            .lua
            .globals()
            .get("__ZOI_HOOKS")
            .map_err(|e| anyhow!(e.to_string()))?;

        if let Ok(hook_list) = registry.get::<Table>("on_project_install") {
            for callback in hook_list.sequence_values::<Function>() {
                let callback = callback.map_err(|e| anyhow!(e.to_string()))?;
                let handled: bool =
                    callback.call(()).map_err(|e| anyhow!(e.to_string()))?;
                if handled {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Executes a custom command registered by a plugin.
    ///
    /// # Errors
    ///
    /// Returns an error if the command registry cannot be accessed or if the
    /// command execution fails.
    pub fn run_command(&self, name: &str, args: Vec<String>) -> Result<bool> {
        let registry: Table = self
            .lua
            .globals()
            .get("__ZOI_COMMANDS")
            .map_err(|e| anyhow!(e.to_string()))?;
        let callback: Value =
            registry.get(name).map_err(|e| anyhow!(e.to_string()))?;
        if let Value::Function(func) = callback {
            func.call::<()>(args).map_err(|e| anyhow!(e.to_string()))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Lists all custom commands registered by plugins.
    ///
    /// # Errors
    ///
    /// Returns an error if the command registry cannot be accessed.
    pub fn list_commands(&self) -> Result<Vec<(String, String)>> {
        let registry: Table = self
            .lua
            .globals()
            .get("__ZOI_COMMANDS")
            .map_err(|e| anyhow!(e.to_string()))?;
        let help_registry: Table = self
            .lua
            .globals()
            .get("__ZOI_COMMAND_HELP")
            .map_err(|e| anyhow!(e.to_string()))?;
        let mut commands = Vec::new();
        for pair in registry.pairs::<String, Value>() {
            let (name, _) = pair.map_err(|e| anyhow!(e.to_string()))?;
            let desc: String = help_registry
                .get(name.clone())
                .unwrap_or_else(|_| String::new());
            commands.push((name, desc));
        }
        Ok(commands)
    }
}

/// Returns the path to the Zoi plugin directory.
///
/// The directory is not created here: looking for plugins on every run
/// would otherwise leave an empty `~/.local/share/zoi/plugins` wherever Zoi
/// runs, including in the root of a system image being built. Code that
/// writes into it creates it.
///
/// # Errors
///
/// Returns an error if the user home directory cannot be found.
pub fn get_plugin_dir() -> Result<PathBuf> {
    Ok(utils::get_user_data_dir()?.join("plugins"))
}

/// Reads the persistent state for plugins from state.json.
fn read_plugin_state() -> Result<HashMap<String, serde_json::Value>> {
    let path = get_plugin_dir()?.join("state.json");
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let content = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&content).unwrap_or_default())
}

/// Writes the persistent state for plugins to state.json.
fn write_plugin_state(
    state: &HashMap<String, serde_json::Value>
) -> Result<()> {
    let plugin_dir = get_plugin_dir()?;
    fs::create_dir_all(&plugin_dir)?;
    let path = plugin_dir.join("state.json");
    let content = serde_json::to_string_pretty(state)?;
    fs::write(path, content)?;
    Ok(())
}

/// Asks the user `prompt` on stderr and reads a yes/no answer from stdin;
/// `false` without a terminal (or under `ZOI_TEST`).
fn ask_trust(prompt: &str) -> bool {
    use std::io::{IsTerminal, Write};
    if std::env::var("ZOI_TEST").is_ok() || !std::io::stdin().is_terminal() {
        return false;
    }
    eprint!("{prompt} [y/N]: ");
    let _ = std::io::stderr().flush();
    let mut input = String::new();
    if std::io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    input.trim().eq_ignore_ascii_case("y")
}
