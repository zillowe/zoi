use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow};
use mlua::{Lua, LuaSerdeExt, Table};
use serde::{Deserialize, Serialize};

/// Appends formatted output to a `String` without an intermediate allocation.
///
/// `write!` is used rather than `push_str(&format!(..))` so each secret is
/// formatted straight into the buffer. The result cannot fail, because the
/// sink is a `String`.
fn emit(content: &mut String, args: std::fmt::Arguments<'_>) {
    use std::fmt::Write as _;
    content
        .write_fmt(args)
        .expect("writing into a String cannot fail");
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
/// A fully parsed `home.lua`.
pub struct HomeConfig {
    /// Packages this record refers to.
    pub packages: Vec<String>,
    /// Packages v2.
    pub packages_v2: HashMap<String, zoi_project::config::PackageSpec>,
    /// The `dotfiles({...})` block: files copied or symlinked into the home
    /// directory.
    pub dotfiles: HashMap<String, String>,
    /// The `env({...})` block: variables written to the user's `env` file.
    pub env: HashMap<String, String>
}

/// Parses a `home.lua` file.
///
/// # Errors
///
/// Returns an error if the file cannot be read, is not valid Lua, or does
/// not evaluate to the shape `home.lua` is expected to produce.
pub fn load_home_lua<P: AsRef<Path>>(path: P) -> Result<HomeConfig> {
    parse_home_lua(&fs::read_to_string(path)?)
}

/// Parses the text of a `home.lua` (see [`load_home_lua`]).
///
/// # Errors
///
/// Returns an error if it is not valid Lua, or does not evaluate to the
/// shape `home.lua` is expected to produce.
pub fn parse_home_lua(content: &str) -> Result<HomeConfig> {
    let lua = Lua::new();

    let packages_data = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let packages_v2_data =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let dotfiles_data =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let env_data = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));

    // Define 'packages' function
    let p_clone = packages_data.clone();
    let pv2_clone = packages_v2_data.clone();
    let packages_fn = lua
        .create_function(move |lua, table: mlua::Table| {
            let mut data = p_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            let mut data_v2 = pv2_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for pair in table.pairs::<mlua::Value, mlua::Value>() {
                let (k, v) = pair?;
                match k {
                    mlua::Value::String(s) => {
                        let key = s.to_str()?.trim().to_string();
                        let spec = lua
                            .from_value::<zoi_project::config::PackageSpec>(
                                v
                            )?;
                        data_v2.insert(key.clone(), spec.clone());
                        let mut ident = key;
                        if let Some(ver) = &spec.version {
                            if ver.starts_with('@') {
                                ident = format!("{ident}{ver}");
                            } else {
                                ident = format!("{ident}@{ver}");
                            }
                        }
                        data.push(ident);
                    }
                    mlua::Value::Integer(_) => {
                        if let mlua::Value::String(s) = v {
                            data.push(s.to_str()?.trim().to_string());
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("packages", packages_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'dotfiles' function
    let d_clone = dotfiles_data.clone();
    let dotfiles_fn = lua
        .create_function(move |_, table: Table| {
            let mut data = d_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for pair in table.pairs::<String, String>() {
                let (k, v) =
                    pair.map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                data.insert(k, v);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("dotfiles", dotfiles_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'env' function
    let e_clone = env_data.clone();
    let env_fn = lua
        .create_function(move |_, table: Table| {
            let mut data = e_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for pair in table.pairs::<String, String>() {
                let (k, v) =
                    pair.map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                data.insert(k, v);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("env", env_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    lua.load(content)
        .exec()
        .map_err(|e| anyhow!("Failed to execute home.lua: {e}"))?;

    Ok(HomeConfig {
        packages: packages_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        packages_v2: packages_v2_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        dotfiles: dotfiles_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        env: env_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone()
    })
}

/// The path a dotfile that is in the way is moved to: `<target>.zoi-bak`,
/// or `<target>.zoi-bak.N` with the first `N` not taken.
fn backup_path(target: &Path) -> std::path::PathBuf {
    let with_suffix = |suffix: &str| {
        let mut name = target.as_os_str().to_os_string();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let first = with_suffix(".zoi-bak");
    if !first.exists() && !first.is_symlink() {
        return first;
    }
    (1u32..u32::MAX)
        .map(|n| with_suffix(&format!(".zoi-bak.{n}")))
        .find(|candidate| !candidate.exists() && !candidate.is_symlink())
        .unwrap_or(first)
}

/// Points `target` at `source` with a symlink.
///
/// An existing symlink is replaced. A real file or directory there is never
/// deleted: it is moved aside to [`backup_path`] first, and the move is
/// reported. It is moved back if the link cannot be created.
///
/// # Errors
///
/// Returns an error if there is no `source`, if the existing target cannot
/// be moved or if the link cannot be created. A file or directory there is
/// then as it was.
pub fn link_dotfile(source: &Path, target: &Path) -> Result<()> {
    // A relative source counts from the directory the link is in.
    let resolved = target.parent().unwrap_or(target).join(source);
    if !resolved.exists() {
        return Err(anyhow!(
            "'{}' does not exist, so '{}' is not linked to it",
            source.display(),
            target.display()
        ));
    }
    let link = || {
        if resolved.is_dir() {
            zoi_core::utils::symlink_dir(source, target)
        } else {
            zoi_core::utils::symlink_file(source, target)
        }
    };
    if target.is_symlink() {
        if fs::read_link(target).is_ok_and(|current| current == source) {
            return Ok(());
        }
        fs::remove_file(target)?;
    } else if target.exists() {
        let backup = backup_path(target);
        fs::rename(target, &backup).map_err(|e| {
            anyhow!(
                "Could not move '{}' aside to '{}': {e}",
                target.display(),
                backup.display()
            )
        })?;
        if let Err(e) = link() {
            fs::rename(&backup, target)?;
            return Err(e.into());
        }
        eprintln!(
            "Moved existing '{}' to '{}'.",
            target.display(),
            backup.display()
        );
        return Ok(());
    }

    link()?;
    Ok(())
}

/// Where the dotfile `target` of a `home.lua` goes: a path inside `home`
/// (for example `.zshrc` or `.config/nvim`).
///
/// `join` alone would also accept an absolute path or `../` segments,
/// letting a `home.lua` put a link anywhere on the filesystem. The last part
/// is not followed when it is a link: the link itself is what is managed,
/// and it leads wherever the dotfiles are kept.
///
/// # Errors
///
/// Returns an error if the path leads out of `home`.
pub fn dotfile_target(home: &Path, target: &str) -> Result<std::path::PathBuf> {
    let path = Path::new(target);
    let place = || -> Result<std::path::PathBuf> {
        let Some(std::path::Component::Normal(name)) =
            path.components().next_back()
        else {
            return Err(anyhow!("it names no file"));
        };
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        if parent.as_os_str().is_empty() {
            return Ok(home.join(name));
        }
        Ok(zoi_core::utils::safe_join(home, parent)?.join(name))
    };
    place().map_err(|e| {
        anyhow!(
            "Dotfile target '{target}' must stay inside the home directory: \
             {e}"
        )
    })
}

/// Links one dotfile of `home.lua`: `target` in `home_dir` to `source`.
fn apply_dotfile(home_dir: &Path, target: &str, source: &str) -> Result<()> {
    let target_path = dotfile_target(home_dir, target)?;

    // Decrypt source path if it's a secret
    let decrypted_source = crate::secret::decrypt_secret(source)?;
    let expanded_source = zoi_core::utils::expand_tilde(&decrypted_source);

    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)?;
    }
    link_dotfile(Path::new(&expanded_source), &target_path)
}

/// Symlinks the configured dotfiles and writes the environment file.
///
/// # Errors
///
/// Returns an error if a dotfile symlink or the environment file cannot
/// be written, or if a declared secret cannot be decrypted. A dotfile that
/// fails does not stop the others or the environment file.
pub fn apply_home_config(config: &HomeConfig) -> Result<()> {
    // Manage dotfiles symlinks
    let home_dir = zoi_core::utils::get_user_home()
        .ok_or_else(|| anyhow!("Could not find home directory"))?;

    let dotfiles: BTreeMap<&String, &String> = config.dotfiles.iter().collect();
    let mut failed = Vec::new();
    for (target, source) in dotfiles {
        if let Err(e) = apply_dotfile(&home_dir, target, source) {
            failed.push(format!("{e:#}"));
        }
    }

    // Apply Environment Variables
    let zoi_env_path = zoi_core::utils::get_user_config_dir()?.join("env");
    let mut env_content = String::from(
        "# Zoi Environment Variables\n# Generated from home.lua\n\n"
    );

    // In a fixed order, so the file changes only when a value does.
    let env: BTreeMap<&String, &String> = config.env.iter().collect();
    for (key, value) in env {
        let decrypted_value = crate::secret::decrypt_secret(value)?;
        // Escape single quotes for shell safety
        let escaped_value = decrypted_value.replace('\'', "'\\''");
        emit(
            &mut env_content,
            format_args!("export {key}='{escaped_value}'\n")
        );
    }

    // Only its owner may read it: the secrets in it are decrypted. An
    // existing file keeps its mode when it is replaced, so that is set first.
    #[cfg(unix)]
    if zoi_env_path.exists() {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&zoi_env_path, fs::Permissions::from_mode(0o600))?;
    }
    zoi_core::atomic::write(&zoi_env_path, env_content, 0o600)?;

    if !failed.is_empty() {
        return Err(anyhow!("{}", failed.join("\n")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dotfile's link may lead out of the home directory, its place may
    /// not.
    #[cfg(unix)]
    #[test]
    fn a_dotfile_stays_in_the_home_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path().join("home");
        fs::create_dir_all(home.join(".config")).expect("home");
        let link = home.join(".zshrc");
        std::os::unix::fs::symlink(dir.path().join("dots"), &link)
            .expect("link");
        assert_eq!(dotfile_target(&home, ".zshrc").expect("inside"), link);
        assert!(dotfile_target(&home, ".config/nvim").is_ok());
        for outside in ["/etc/passwd", "../x", ".config/../../x", "..", ""] {
            assert!(dotfile_target(&home, outside).is_err(), "{outside}");
        }
    }

    /// A real file or directory in the way is moved aside (numbered when a
    /// backup exists), never deleted, and the link is created; an existing
    /// link is replaced.
    #[test]
    fn link_dotfile_backs_up_files_and_directories() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source_file = dir.path().join("zshrc");
        let source_dir = dir.path().join("nvim");
        fs::write(&source_file, "new").expect("source");
        fs::create_dir_all(&source_dir).expect("source dir");

        let target_file = dir.path().join(".zshrc");
        fs::write(&target_file, "mine").expect("target");
        fs::write(dir.path().join(".zshrc.zoi-bak"), "older").expect("bak");
        link_dotfile(&source_file, &target_file).expect("link file");
        assert_eq!(
            fs::read_link(&target_file).expect("is a link"),
            source_file
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(".zshrc.zoi-bak.1"))
                .expect("backup"),
            "mine"
        );

        let target_dir = dir.path().join(".config-nvim");
        fs::create_dir_all(&target_dir).expect("target dir");
        fs::write(target_dir.join("init.lua"), "mine").expect("file");
        link_dotfile(&source_dir, &target_dir).expect("link dir");
        assert_eq!(fs::read_link(&target_dir).expect("is a link"), source_dir);
        assert!(dir.path().join(".config-nvim.zoi-bak/init.lua").is_file());

        // Re-linking over the link backs nothing up.
        link_dotfile(&source_file, &target_file).expect("relink");
        assert!(!dir.path().join(".zshrc.zoi-bak.2").exists());
    }
}
