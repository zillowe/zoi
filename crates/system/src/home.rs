//! `home.lua`: what it declares, and the parts of carrying it out that need
//! no packages.

use std::collections::{BTreeMap, HashMap, btree_map};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use mlua::{Lua, LuaSerdeExt, Table};
use serde::{Deserialize, Serialize};

pub mod desktop;
pub mod dotfile;
pub mod env;
pub mod files;
pub mod flatpak;
pub mod generations;
pub mod record;
pub mod services;

use self::desktop::Desktop;
use self::dotfile::Dotfile;
use self::files::Want;
use self::record::{Entry, Record, State};
use self::services::HomeService;

/// A fully parsed `home.lua`.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(default)]
pub struct HomeConfig {
    /// Packages this record refers to.
    pub packages: Vec<String>,
    /// Packages v2.
    pub packages_v2: HashMap<String, zoi_project::config::PackageSpec>,
    /// The `dotfiles({...})` block: links and files in the home directory.
    pub dotfiles: HashMap<String, Dotfile>,
    /// The `env({...})` block: variables written to the user's `env` file.
    pub env: HashMap<String, String>,
    /// The `services({...})` block: background services of the user.
    pub services: HashMap<String, HomeService>,
    /// The `desktop({...})` block: settings of GNOME and KDE.
    pub desktop: Desktop
}

/// `~/.config/zoi/home.lua`.
///
/// # Errors
///
/// Returns an error if the user has no home directory.
pub fn home_lua_path() -> Result<PathBuf> {
    Ok(home_dir()?.join(".config/zoi/home.lua"))
}

/// The user's home directory.
fn home_dir() -> Result<PathBuf> {
    zoi_core::utils::get_user_home()
        .ok_or_else(|| anyhow!("Could not find home directory"))
}

/// Parses a `home.lua` file.
///
/// # Errors
///
/// Returns an error if the file cannot be read, is not valid Lua, or does
/// not evaluate to the shape `home.lua` is expected to produce.
pub fn load_home_lua<P: AsRef<Path>>(path: P) -> Result<HomeConfig> {
    let path = path.as_ref();
    let content = fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?;
    parse_home_lua_at(&content, path)
}

/// Parses the text of the user's own `home.lua` ([`home_lua_path`]).
///
/// # Errors
///
/// Returns an error if it is not valid Lua, or does not evaluate to the
/// shape `home.lua` is expected to produce.
pub fn parse_home_lua(content: &str) -> Result<HomeConfig> {
    parse_home_lua_at(content, &home_lua_path()?)
}

/// What `SYSTEM.HOST` is: the name of this computer.
fn host_name() -> Option<String> {
    let name = if cfg!(target_os = "linux") {
        fs::read_to_string("/proc/sys/kernel/hostname").ok()
    } else if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else {
        std::process::Command::new("hostname")
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
    }?;
    Some(name.trim().to_string()).filter(|name| !name.is_empty())
}

/// What `SYSTEM.USER` is: the name of this user.
fn user_name() -> Option<String> {
    #[cfg(unix)]
    {
        nix::unistd::User::from_uid(nix::unistd::getuid())
            .ok()
            .flatten()
            .map(|user| user.name)
    }
    #[cfg(not(unix))]
    {
        std::env::var("USERNAME").ok()
    }
}

/// Sets the globals `SYSTEM` and `HERE` for the `home.lua` at `path`.
///
/// `SYSTEM` refuses names it does not have. Above all the desktop
/// (`SYSTEM.DE`): there is none over SSH, so what depends on it would be
/// removed by an apply from there.
fn set_values(lua: &Lua, path: &Path) -> mlua::Result<()> {
    let system = lua.create_table()?;
    let platform = zoi_core::utils::get_platform().unwrap_or_default();
    let (os, arch) = platform.split_once('-').unwrap_or_default();
    system.set("OS", os)?;
    system.set("ARCH", arch)?;
    system.set("DISTRO", zoi_core::utils::get_linux_distribution())?;
    system.set("HOST", host_name())?;
    system.set("USER", user_name())?;
    let meta = lua.create_table()?;
    meta.set(
        "__index",
        lua.create_function(|_, (_, name): (Table, mlua::Value)| {
            let name = name.to_string()?;
            match name.as_str() {
                // Not known on this computer.
                "OS" | "ARCH" | "DISTRO" | "HOST" | "USER" => {
                    Ok(mlua::Value::Nil)
                }
                "DE" => Err(mlua::Error::runtime(
                    "home.lua has no SYSTEM.DE: there is no desktop over SSH, \
                     and applying the file there would remove what depends on \
                     it. Settings of a desktop that is not installed are \
                     skipped, so no condition is needed"
                )),
                _ => Err(mlua::Error::runtime(format!(
                    "home.lua has no SYSTEM.{name}: it has OS, ARCH, DISTRO, \
                     HOST and USER"
                )))
            }
        })?
    )?;
    system.set_metatable(Some(meta))?;
    lua.globals().set("SYSTEM", system)?;
    let here = path.parent().unwrap_or_else(|| Path::new("."));
    lua.globals().set("HERE", here.to_string_lossy())
}

/// Whether every shell takes `name` as the name of a variable.
fn is_variable_name(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Parses the text of the `home.lua` at `path`. `HERE` in it is the folder
/// the file really is in, when `path` is a link, and `require` starts there.
///
/// # Errors
///
/// Returns an error if it is not valid Lua, or does not evaluate to the
/// shape `home.lua` is expected to produce.
pub fn parse_home_lua_at(content: &str, path: &Path) -> Result<HomeConfig> {
    let path = real_path(path);
    let lua = Lua::new();
    set_values(&lua, &path).map_err(|e| anyhow!(e.to_string()))?;

    let packages_data = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let packages_v2_data =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let dotfiles_data =
        std::sync::Arc::new(std::sync::Mutex::new(
            HashMap::<String, Dotfile>::new()
        ));
    let env_data = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let desktop_data =
        std::sync::Arc::new(std::sync::Mutex::new(Desktop::default()));
    let services_data =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));

    // Define 'packages' function
    let p_clone = packages_data.clone();
    let pv2_clone = packages_v2_data.clone();
    let packages_fn = lua
        .create_function(move |lua, table: mlua::Table| {
            let mut data = p_clone.lock().map_err(|_| {
                mlua::Error::runtime("home.lua configuration state is poisoned")
            })?;
            let mut data_v2 = pv2_clone.lock().map_err(|_| {
                mlua::Error::runtime("home.lua configuration state is poisoned")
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
        .create_function(move |lua, table: Table| {
            let mut data = d_clone.lock().map_err(|_| {
                mlua::Error::runtime("home.lua configuration state is poisoned")
            })?;
            for pair in table.pairs::<String, mlua::Value>() {
                let (k, v) = pair?;
                let wrong = |e: &dyn std::fmt::Display| {
                    mlua::Error::runtime(format!("dotfiles: '{k}' {e}"))
                };
                let v = match v {
                    mlua::Value::String(source) => {
                        Dotfile::Link(source.to_str()?.to_string())
                    }
                    mlua::Value::Table(_) => {
                        Dotfile::Table(lua.from_value(v).map_err(|e| {
                            wrong(&format!("is not understood: {e}"))
                        })?)
                    }
                    _ => {
                        return Err(wrong(&"is neither a path nor a table"));
                    }
                };
                v.check().map_err(|e| wrong(&e))?;
                let place = files::normal_key(&k)
                    .map_err(|e| mlua::Error::runtime(e.to_string()))?;
                let other = data.keys().find(|other| {
                    **other != k
                        && files::normal_key(other)
                            .is_ok_and(|other| other == place)
                });
                if let Some(other) = other {
                    return Err(mlua::Error::runtime(format!(
                        "dotfiles: '{k}' and '{other}' are the same place"
                    )));
                }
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
                mlua::Error::runtime("home.lua configuration state is poisoned")
            })?;
            for pair in table.pairs::<String, String>() {
                let (k, v) =
                    pair.map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                if !is_variable_name(&k) {
                    return Err(mlua::Error::runtime(format!(
                        "env: '{k}' cannot be the name of a variable: only \
                         letters, digits and _ can, and no digit comes first"
                    )));
                }
                data.insert(k, v);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("env", env_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'services' function
    let s_clone = services_data.clone();
    let services_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = s_clone.lock().map_err(|_| {
                mlua::Error::runtime("home.lua configuration state is poisoned")
            })?;
            for pair in table.pairs::<String, mlua::Value>() {
                let (k, v) = pair?;
                let wrong = |e: &dyn std::fmt::Display| {
                    mlua::Error::runtime(format!("services: '{k}': {e}"))
                };
                if !v.is_table() {
                    return Err(wrong(
                        &"it has to be a table, as in { enable = true }"
                    ));
                }
                let service: HomeService =
                    lua.from_value(v).map_err(|e| wrong(&e))?;
                service.check(&k).map_err(|e| wrong(&e))?;
                services::check_new(&data, &k).map_err(|e| wrong(&e))?;
                data.insert(k, service);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("services", services_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'desktop' function
    let k_clone = desktop_data.clone();
    let desktop_fn = lua
        .create_function(move |lua, table: mlua::Value| {
            let mut data = k_clone.lock().map_err(|_| {
                mlua::Error::runtime("home.lua configuration state is poisoned")
            })?;
            let desktop = Desktop::parse(lua.from_value(table)?)
                .map_err(|e| mlua::Error::runtime(format!("{e:#}")))?;
            data.extend(desktop);
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("desktop", desktop_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // The name is what `require` starts from.
    lua.load(content)
        .set_name(format!("@{}", path.display()))
        .exec()
        .map_err(|e| anyhow!("Failed to execute home.lua: {e}"))?;

    Ok(HomeConfig {
        packages: packages_data
            .lock()
            .map_err(|_| anyhow!("home.lua configuration state is poisoned"))?
            .clone(),
        packages_v2: packages_v2_data
            .lock()
            .map_err(|_| anyhow!("home.lua configuration state is poisoned"))?
            .clone(),
        dotfiles: dotfiles_data
            .lock()
            .map_err(|_| anyhow!("home.lua configuration state is poisoned"))?
            .clone(),
        env: env_data
            .lock()
            .map_err(|_| anyhow!("home.lua configuration state is poisoned"))?
            .clone(),
        services: services_data
            .lock()
            .map_err(|_| anyhow!("home.lua configuration state is poisoned"))?
            .clone(),
        desktop: desktop_data
            .lock()
            .map_err(|_| anyhow!("home.lua configuration state is poisoned"))?
            .clone()
    })
}

/// `path` without the links in it. One that is not there stays, made
/// absolute.
#[must_use]
pub fn real_path(path: &Path) -> PathBuf {
    path.canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// The path a dotfile that is in the way is moved to: `<target>.zoi-bak`,
/// or `<target>.zoi-bak.N` with the first `N` not taken.
fn backup_path(target: &Path) -> PathBuf {
    let with_suffix = |suffix: &str| {
        let mut name = target.as_os_str().to_os_string();
        name.push(suffix);
        PathBuf::from(name)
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

/// Whether `source` is in the place `target`, or inside it, where it would be
/// gone once a link takes that place.
fn is_same_place(source: &Path, target: &Path) -> bool {
    // The links on the way count, what the last part leads to does not: a
    // link there is what is replaced.
    let place = |path: &Path| {
        let name = path.file_name()?;
        Some(real_path(path.parent()?).join(name))
    };
    let (Some(from), Some(to)) = (place(source), place(target)) else {
        return false;
    };
    from == to || (from.starts_with(&to) && !target.is_symlink())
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
pub fn dotfile_target(home: &Path, target: &str) -> Result<PathBuf> {
    let path = Path::new(target);
    let place = || -> Result<PathBuf> {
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

/// The files `config` declares, by their names in the record. The variables
/// of the `others`, which were applied from other files, stay set. What is
/// second is wrong with the variables.
///
/// # Errors
///
/// Returns an error if there is no configuration directory for the user.
pub fn wanted_files<'a>(
    config: &'a HomeConfig,
    others: impl Iterator<Item = &'a HomeConfig>,
    home: &Path
) -> Result<(BTreeMap<String, Result<Want, String>>, Vec<String>)> {
    let mut wanted = BTreeMap::new();
    for (target, dotfile) in &config.dotfiles {
        let key = files::normal_key(target)?;
        let want = dotfile
            .want(&home.join(&key))
            .map_err(|e| format!("'{target}' stays as it is: {e:#}"));
        wanted.insert(key, want);
    }

    // In a fixed order, so the file changes only when a value does.
    let mut env: BTreeMap<&String, &String> =
        others.flat_map(|other| &other.env).collect();
    env.extend(&config.env);
    if env.is_empty() {
        return Ok((wanted, Vec::new()));
    }
    let (files, mut problems) = env::wanted(&env, home)?;
    for (key, want) in files {
        match wanted.entry(key) {
            btree_map::Entry::Occupied(taken) => problems.push(format!(
                "'{}' is where Zoi writes the variables of `env`: it cannot \
                 be in `dotfiles` too",
                taken.key()
            )),
            btree_map::Entry::Vacant(free) => {
                free.insert(Ok(want));
            }
        }
    }
    Ok((wanted, problems))
}

/// Takes what the entries of `before` that `touches` names put in `home`
/// into `record`, when an earlier Zoi, which kept no record, did so.
///
/// # Errors
///
/// Returns an error if there is no configuration directory for the user.
pub fn adopt(
    record: &mut Record,
    home: &Path,
    file: &Path,
    before: &HomeConfig,
    touches: impl Fn(&str, &str) -> bool
) -> Result<()> {
    let mut add = |key: String, state: State| {
        record.files.entry(key).or_insert_with(|| Entry {
            state,
            earlier: None,
            pending: false,
            before: None,
            dir: None,
            by: file.to_path_buf()
        });
    };
    for (target, dotfile) in &before.dotfiles {
        let (true, Ok(key), Some(Ok(to))) = (
            touches("dotfiles", target),
            files::normal_key(target),
            dotfile.link_target()
        ) else {
            continue;
        };
        if fs::read_link(home.join(&key)).is_ok_and(|current| current == to) {
            add(key, State::Link { to });
        }
    }
    // The only one there was.
    let key = files::key_of(home, &env::Places::new(home)?.posix);
    if before.env.keys().any(|name| touches("env", name))
        && let Ok(content) = fs::read(home.join(&key))
        && content.starts_with(env::HEADER.as_bytes())
    {
        add(
            key,
            State::File {
                hash: files::hash(&content),
                mode: "0600".to_string(),
                private: true
            }
        );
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

    /// A file cannot lead to itself, nor a folder to something in it.
    #[test]
    fn a_place_is_not_its_own_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let at = |name: &str| dir.path().join(name);
        fs::create_dir_all(at("folder/inside")).expect("folder");
        fs::write(at(".vimrc"), "mine").expect("file");
        assert!(is_same_place(&at(".vimrc"), &at(".vimrc")));
        assert!(is_same_place(&at("folder/../.vimrc"), &at(".vimrc")));
        assert!(is_same_place(&at("folder/inside"), &at("folder")));
        assert!(!is_same_place(&at(".vimrc"), &at("folder/.vimrc")));
        assert!(!is_same_place(&at("folder"), &at("folder/inside")));
    }

    /// `SYSTEM`, `HERE` and `require` go by the computer and by where the
    /// file really is.
    #[cfg(unix)]
    #[test]
    fn the_file_knows_where_it_is() {
        let dir = tempfile::tempdir().expect("temp dir");
        let dots = real_path(dir.path()).join("dots");
        fs::create_dir_all(&dots).expect("dots");
        fs::write(dots.join("more.lua"), "return { EDITOR = 'nvim' }")
            .expect("more.lua");
        let file = dots.join("home.lua");
        fs::write(
            &file,
            "env(require('./more'))\nenv({ OS = SYSTEM.OS, HOST = SYSTEM.HOST \
             })\ndotfiles({ ['.zshrc'] = HERE .. '/zshrc' })\n"
        )
        .expect("home.lua");
        let link = dir.path().join("home.lua");
        std::os::unix::fs::symlink(&file, &link).expect("link");
        for path in [&file, &link] {
            let config = load_home_lua(path).expect("home.lua");
            assert_eq!(config.env.get("EDITOR").expect("required"), "nvim");
            assert!(config.env.contains_key("OS"));
            assert_eq!(
                config
                    .dotfiles
                    .get(".zshrc")
                    .and_then(Dotfile::link)
                    .map(PathBuf::from),
                Some(dots.join("zshrc"))
            );
        }
    }

    /// What a mistake in the file is told as.
    #[test]
    fn mistakes_are_named() {
        let error = |text: &str| {
            let path = Path::new("/nowhere/home.lua");
            let error = parse_home_lua_at(text, path).expect_err(text);
            format!("{error:#}")
        };
        assert!(error("env({ ['A B'] = 'x' })").contains("'A B'"));
        assert!(error("env({ ['1A'] = 'x' })").contains("'1A'"));
        assert!(error("if SYSTEM.DE == 'kde' then end").contains("SSH"));
        assert!(error("env({ A = SYSTEM.HOTS })").contains("SYSTEM.HOTS"));
        let twice = "dotfiles({ ['a/b'] = 'x', ['a//b'] = 'y' })";
        assert!(error(twice).contains("same place"));
        assert!(error("dotfiles({ ['/etc/x'] = 'x' })").contains("inside"));
        // One call can still change what another said.
        let again = "env({ A = '1' }) env({ A = '2' })
            dotfiles({ a = 'x' }) dotfiles({ a = 'y' })";
        let config = parse_home_lua_at(again, Path::new("/nowhere/home.lua"))
            .expect("the last one counts");
        assert_eq!(config.dotfiles.get("a"), Some(&"y".into()));
    }
}
