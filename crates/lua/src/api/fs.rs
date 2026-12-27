use std::fs;
use std::path::Path;

use mlua::{self, Lua, Table};
use walkdir::WalkDir;
use zoi_core::utils;
/// Exposes filesystem and staging utilities to the Lua environment.
///
/// This module provides the "Staging Engine" for Zoi packages. Key functions
/// include:
/// - `zcp`: Stages files and directories into the `STAGING_DIR` using
///   origin-aware placeholders.
/// - `zln`: Records symbolic link creation to be performed during the final
///   installation.
/// - `zmkdir`: Records directory creation.
/// - `zchmod`/`zchown`/`zsetcap`: Records metadata changes for staged files.
///
/// These functions do not always perform immediate actions; instead, they often
/// record operations into `__ZoiBuildOperations` for the Rust engine to execute
/// atomically during the staging-to-store move.
/// Adds file downloading utilities to the Lua environment.
///
/// # Errors
///
/// Returns an error if the `UTILS` table cannot be found or if setting the
/// `FILE` function fails.
pub fn add_file_util(lua: &Lua, quiet: bool) -> Result<(), mlua::Error> {
    let file_fn = lua.create_function(
        move |lua, (url, path): (String, String)| -> Result<(), mlua::Error> {
            // Like UTILS.DOWNLOAD, the file lands in the build directory and
            // must stay inside it.
            let build_dir_str = super::build_dir(lua)?;
            let dest =
                utils::safe_join(Path::new(&build_dir_str), Path::new(&path))
                    .map_err(|e| {
                    mlua::Error::RuntimeError(format!(
                        "UTILS.FILE: invalid destination '{path}': {e}"
                    ))
                })?;
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            }
            super::download::download_with_progress(&url, &dest, quiet)
        }
    )?;

    let utils_table: Table = lua.globals().get("UTILS")?;
    utils_table.set("FILE", file_fn)?;

    Ok(())
}

/// Records that `source` is to be staged as `destination`. With `follow`, the
/// name of the function that was called, the content of the file a link leads
/// to is staged in place of the link.
fn record_copy(
    lua: &Lua,
    source: String,
    destination: String,
    follow: Option<&str>
) -> Result<(), mlua::Error> {
    let ops_table: Table =
        if let Ok(t) = lua.globals().get("__ZoiBuildOperations") {
            t
        } else {
            let new_t = lua.create_table()?;
            lua.globals().set("__ZoiBuildOperations", new_t.clone())?;
            new_t
        };
    let op = lua.create_table()?;
    op.set("op", "zcp")?;
    op.set("source", source)?;
    op.set("destination", destination)?;
    op.set("follow", follow)?;
    ops_table.push(op)
}

/// Adds the `zcp` function to the Lua environment for staging files.
///
/// # Errors
///
/// Returns an error if the `zcp` function cannot be set in the global
/// environment.
pub fn add_zcp(lua: &Lua) -> Result<(), mlua::Error> {
    let zcp_fn =
        lua.create_function(|lua, (source, destination): (String, String)| {
            record_copy(lua, source, destination, None)
        })?;
    lua.globals().set("zcp", zcp_fn)?;
    Ok(())
}

/// The directory name a package's licenses and docs go under: the package
/// name, or `<name>-<sub>` for a sub-package other than `main`, so two
/// sub-packages of one package never ship the same file (as Arch names its
/// split packages, e.g. `systemd-libs`).
///
/// A package in a nested repository gets the last part of that repository in
/// front, as `main/fcitx5/anthy` and `main/ibus/anthy` share a name: these
/// use `fcitx5-anthy` and `ibus-anthy`. A name that already starts with it
/// (`main/gnome/gnome-shell`) stays as it is.
fn staging_dir_name(lua: &Lua) -> Result<String, mlua::Error> {
    let pkg_table: Table = lua.globals().get("PKG")?;
    let pkg_name: String = pkg_table
        .get("name")
        .unwrap_or_else(|_| "unknown".to_string());
    let repo: String = pkg_table.get("repo").unwrap_or_default();
    let pkg_name = match repo.trim_matches('/').rsplit_once('/') {
        Some((_, parent)) if !pkg_name.starts_with(parent) => {
            format!("{parent}-{pkg_name}")
        }
        _ => pkg_name
    };
    let sub: Option<String> = lua.globals().get("SUBPKG").ok();
    Ok(match sub.as_deref() {
        Some(sub) if !sub.is_empty() && sub != "main" => {
            format!("{pkg_name}-{sub}")
        }
        _ => pkg_name
    })
}

/// The file name a staged license or doc gets: `name` when given, else the
/// source's own file name.
fn staged_file_name(
    source: &str,
    name: Option<String>
) -> Result<String, mlua::Error> {
    if let Some(name) = name {
        if name.is_empty() || name.contains('/') || name == ".." {
            return Err(mlua::Error::RuntimeError(format!(
                "Invalid file name '{name}': expected a plain file name"
            )));
        }
        return Ok(name);
    }
    Path::new(source)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .ok_or_else(|| {
            mlua::Error::RuntimeError(format!("Invalid source path '{source}'"))
        })
}

/// Whether the package is being built for the system scope.
fn is_system_scope(lua: &Lua) -> Result<bool, mlua::Error> {
    let zoi_table: Table = lua.globals().get("ZOI")?;
    let scope: String = zoi_table
        .get("scope")
        .unwrap_or_else(|_| "user".to_string());
    Ok(scope == "system")
}

/// Adds the `zlicense` function to the Lua environment for staging licenses.
///
/// `zlicense(source [, name])` installs `source` (relative to the build
/// directory or `${pkgluadir}`) as `/usr/share/licenses/<dir>/<name>` in
/// system scope, or `${pkgstore}/<name>` otherwise; see `staging_dir_name`.
/// Of a link, the content of the file it leads to is installed.
///
/// # Errors
///
/// Returns an error if the `zlicense` function cannot be set in the global
/// environment.
pub fn add_zlicense(lua: &Lua) -> Result<(), mlua::Error> {
    let zlicense_fn = lua.create_function(
        |lua, (source, name): (String, Option<String>)| {
            let filename = staged_file_name(&source, name)?;
            let destination = if is_system_scope(lua)? {
                format!(
                    "${{usrroot}}/usr/share/licenses/{}/{filename}",
                    staging_dir_name(lua)?
                )
            } else {
                format!("${{pkgstore}}/{filename}")
            };

            record_copy(lua, source, destination, Some("zlicense"))
        }
    )?;
    lua.globals().set("zlicense", zlicense_fn)?;
    Ok(())
}

/// Adds the `zdoc` function to the Lua environment for staging documentation
/// files.
///
/// `zdoc(source [, name])` installs `source` as
/// `/usr/share/doc/<dir>/<name>` in system scope, or
/// `${pkgstore}/doc/<name>` otherwise; see `staging_dir_name`. Of a link, the
/// content of the file it leads to is installed.
///
/// # Errors
///
/// Returns an error if the `zdoc` function cannot be set in the global
/// environment.
pub fn add_zdoc(lua: &Lua) -> Result<(), mlua::Error> {
    let zdoc_fn = lua.create_function(
        |lua, (source, name): (String, Option<String>)| {
            let filename = staged_file_name(&source, name)?;
            let destination = if is_system_scope(lua)? {
                format!(
                    "${{usrroot}}/usr/share/doc/{}/{filename}",
                    staging_dir_name(lua)?
                )
            } else {
                format!("${{pkgstore}}/doc/{filename}")
            };

            record_copy(lua, source, destination, Some("zdoc"))
        }
    )?;
    lua.globals().set("zdoc", zdoc_fn)?;
    Ok(())
}

/// The manual section a man page's file name implies: the leading digit of
/// its extension (`foo.1` and `foo.1.gz` are in section 1, `bar.3pm` in
/// section 3), or `None` when the name carries no section.
fn man_section_of(path: &Path) -> Option<String> {
    let mut name = path.file_name()?.to_str()?;
    for compressed in [".gz", ".bz2", ".xz", ".zst"] {
        if let Some(stripped) = name.strip_suffix(compressed) {
            name = stripped;
            break;
        }
    }
    let (_, ext) = name.rsplit_once('.')?;
    let first = ext.chars().next()?;
    first.is_ascii_digit().then(|| first.to_string())
}

/// Where a `zman` source lives: `${pkgluadir}` expanded to the package
/// directory, otherwise the build directory, falling back to the package
/// directory as `zcp` does.
fn resolve_zman_source(lua: &Lua, source: &str) -> std::path::PathBuf {
    let pkgluadir: Option<String> = lua
        .globals()
        .get::<Table>("LOCATION")
        .ok()
        .and_then(|loc| loc.raw_get::<Option<String>>("PKGLUADIR").ok())
        .flatten();
    if source.contains("${pkgluadir}") {
        return std::path::PathBuf::from(
            source.replace("${pkgluadir}", pkgluadir.as_deref().unwrap_or("."))
        );
    }
    let p = Path::new(source);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    if let Some(build_dir) = super::opt_build_dir(lua) {
        let in_build = Path::new(&build_dir).join(p);
        if in_build.exists() {
            return in_build;
        }
    }
    if let Some(dir) = pkgluadir {
        let in_pkg = Path::new(&dir).join(p);
        if in_pkg.exists() {
            return in_pkg;
        }
    }
    p.to_path_buf()
}

/// The page in the same directory that the link `file` is another name for
/// (`bar.1 -> foo.1`), if it is there.
fn page_beside(file: &Path) -> Option<std::path::PathBuf> {
    let target = fs::read_link(file).ok()?;
    let is_name = target.file_name() == Some(target.as_os_str());
    (is_name && file.exists()).then(|| file.with_file_name(target))
}

/// Adds the `zman` function to the Lua environment for staging manual pages.
///
/// `zman(source [, section])` stages a man page, or every man page under a
/// directory (recursively). `source` is relative to the build directory (or
/// the package directory, or `${pkgluadir}/...`). Each page goes to
/// `man<N>/`, `N` being `section` when given, else the leading digit of the
/// page's extension (`foo.1`, `bar.5.gz`, `baz.3pm`). A single file without
/// one goes to `man1`; files in a directory without one are skipped. Of a
/// link, the content of the page it leads to is installed, unless it is
/// another name for a page that is staged beside it.
///
/// # Errors
///
/// Returns an error if the `zman` function cannot be set in the global
/// environment.
pub fn add_zman(lua: &Lua) -> Result<(), mlua::Error> {
    let zman_fn = lua.create_function(
        |lua, (source, section): (String, Option<String>)| {
            let zoi_table: Table = lua.globals().get("ZOI")?;
            let scope: String = zoi_table
                .get("scope")
                .unwrap_or_else(|_| "user".to_string());

            let root = resolve_zman_source(lua, &source);
            // (zcp source as written, man section, whether a link is followed)
            let mut pages: Vec<(String, String, bool)> = Vec::new();

            if root.is_dir() {
                let prefix = source.trim_end_matches('/');
                let mut files: Vec<std::path::PathBuf> = WalkDir::new(&root)
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|e| !e.file_type().is_dir())
                    .map(|e| e.path().to_path_buf())
                    .collect();
                files.sort();
                let section_of = |file: &Path| {
                    section.clone().or_else(|| man_section_of(file))
                };
                for file in &files {
                    let Some(sec) = section_of(file) else {
                        continue;
                    };
                    let is_alias = page_beside(file).is_some_and(|page| {
                        files.contains(&page)
                            && section_of(&page).as_ref() == Some(&sec)
                    });
                    let rel = file.strip_prefix(&root).map_err(|e| {
                        mlua::Error::RuntimeError(e.to_string())
                    })?;
                    let rel =
                        utils::with_forward_slashes(&rel.to_string_lossy());
                    pages.push((format!("{prefix}/{rel}"), sec, !is_alias));
                }
            } else {
                let sec = section
                    .clone()
                    .or_else(|| man_section_of(Path::new(&source)))
                    .unwrap_or_else(|| "1".to_string());
                pages.push((source.clone(), sec, true));
            }

            for (page, sec, follow) in pages {
                let filename = Path::new(&page)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| {
                        mlua::Error::RuntimeError(format!(
                            "Invalid source path for zman: {page}"
                        ))
                    })?
                    .to_string();
                let destination = if scope == "system" {
                    format!("${{usrroot}}/usr/share/man/man{sec}/{filename}")
                } else {
                    format!("${{pkgstore}}/man/man{sec}/{filename}")
                };
                record_copy(lua, page, destination, follow.then_some("zman"))?;
            }
            Ok(())
        }
    )?;
    lua.globals().set("zman", zman_fn)?;
    Ok(())
}

/// Adds the `zshell` function to the Lua environment for staging shell
/// completions. Of a link, the content of the file it leads to is installed.
///
/// # Errors
///
/// Returns an error if the `zshell` function cannot be set in the global
/// environment.
pub fn add_zshell(lua: &Lua) -> Result<(), mlua::Error> {
    let zshell_fn =
        lua.create_function(|lua, (source, shell): (String, String)| {
            let filename = Path::new(&source)
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| {
                    mlua::Error::RuntimeError(
                        "Invalid source path for zshell".to_string()
                    )
                })?
                .to_string();

            let destination = format!("${{pkgstore}}/shell/{shell}/{filename}");
            record_copy(lua, source, destination, Some("zshell"))?;

            let shells_table: Table =
                if let Ok(t) = lua.globals().get("__ZoiPackageShells") {
                    t
                } else {
                    let new_t = lua.create_table()?;
                    lua.globals().set("__ZoiPackageShells", new_t.clone())?;
                    new_t
                };

            let shell_files: Vec<String> =
                shells_table.get(&*shell).unwrap_or_default();
            let mut shell_files = shell_files;
            shell_files.push(filename);
            shells_table.set(shell, shell_files)?;

            Ok(())
        })?;
    lua.globals().set("zshell", zshell_fn)?;
    Ok(())
}

/// Adds the `zsed` function to the Lua environment for text replacements in
/// files.
///
/// # Errors
///
/// Returns an error if the `zsed` function cannot be set in the global
/// environment.
pub fn add_zsed(lua: &Lua, quiet: bool) -> Result<(), mlua::Error> {
    let zsed_fn = lua.create_function(
        move |lua, (pattern, replacement, file): (String, String, String)| {
            let build_dir_str = super::build_dir(lua)?;
            let path = Path::new(&build_dir_str).join(&file);

            let content = std::fs::read_to_string(&path).map_err(|e| {
                mlua::Error::RuntimeError(format!("Failed to read {file}: {e}"))
            })?;

            let re = regex::Regex::new(&pattern).map_err(|e| {
                mlua::Error::RuntimeError(format!(
                    "Invalid regex '{pattern}': {e}"
                ))
            })?;

            let new_content = re.replace_all(&content, replacement.as_str());

            std::fs::write(&path, new_content.as_bytes()).map_err(|e| {
                mlua::Error::RuntimeError(format!(
                    "Failed to write {file}: {e}"
                ))
            })?;

            if !quiet {
                println!("Applied sed replacement to {file}");
            }

            Ok(())
        }
    )?;
    lua.globals().set("zsed", zsed_fn)?;
    Ok(())
}

/// Adds the `zln` function to the Lua environment for creating symbolic links.
///
/// # Errors
///
/// Returns an error if the `zln` function cannot be set in the global
/// environment.
pub fn add_zln(lua: &Lua) -> Result<(), mlua::Error> {
    let zln_fn =
        lua.create_function(|lua, (target, link): (String, String)| {
            let ops_table: Table =
                if let Ok(t) = lua.globals().get("__ZoiBuildOperations") {
                    t
                } else {
                    let new_t = lua.create_table()?;
                    lua.globals().set("__ZoiBuildOperations", new_t.clone())?;
                    new_t
                };
            let op = lua.create_table()?;
            op.set("op", "zln")?;
            op.set("target", target)?;
            op.set("link", link)?;
            ops_table.push(op)?;
            Ok(())
        })?;
    lua.globals().set("zln", zln_fn)?;
    Ok(())
}

/// Adds the `zchmod` function to the Lua environment for changing file
/// permissions.
///
/// # Errors
///
/// Returns an error if the `zchmod` function cannot be set in the global
/// environment.
pub fn add_zchmod(lua: &Lua) -> Result<(), mlua::Error> {
    let zchmod_fn =
        lua.create_function(|lua, (path, mode): (String, mlua::Value)| {
            let mode = parse_mode(&mode).map_err(mlua::Error::RuntimeError)?;
            let ops_table: Table =
                if let Ok(t) = lua.globals().get("__ZoiBuildOperations") {
                    t
                } else {
                    let new_t = lua.create_table()?;
                    lua.globals().set("__ZoiBuildOperations", new_t.clone())?;
                    new_t
                };
            let op = lua.create_table()?;
            op.set("op", "zchmod")?;
            op.set("path", path)?;
            op.set("mode", mode)?;
            ops_table.push(op)?;
            Ok(())
        })?;
    lua.globals().set("zchmod", zchmod_fn)?;
    Ok(())
}

/// Parses a `zchmod` mode.
///
/// An integer is used as is (`493` is `0755`). A string is octal, as modes
/// are written everywhere else: `"0755"`, `"755"` and `"0o755"` all mean
/// `0755`. Lua would otherwise turn the string `"0755"` into the decimal
/// number 755 (octal 1363), which silently produced broken permissions.
///
/// # Errors
///
/// Returns an error for a non-octal string, a fractional or negative number,
/// or a mode above `0o7777`.
pub fn parse_mode(mode: &mlua::Value) -> Result<u32, String> {
    let parsed = match mode {
        mlua::Value::Integer(n) => u32::try_from(*n).ok(),
        mlua::Value::Number(n) if n.fract() == 0.0 && n.abs() < 1e9 => {
            u32::try_from(*n as i64).ok()
        }
        mlua::Value::String(s) => {
            let text = s.to_string_lossy();
            let digits = text.trim();
            let digits = digits.strip_prefix("0o").unwrap_or(digits);
            u32::from_str_radix(digits, 8).ok()
        }
        _ => None
    };
    match parsed {
        Some(mode) if mode <= 0o7777 => Ok(mode),
        _ => Err(format!(
            "zchmod: invalid mode {mode:?}: use an octal string such as \
             \"0755\" or an integer such as 493"
        ))
    }
}

/// Adds the `zchown` function to the Lua environment for changing file
/// ownership.
///
/// # Errors
///
/// Returns an error if the `zchown` function cannot be set in the global
/// environment.
pub fn add_zchown(lua: &Lua) -> Result<(), mlua::Error> {
    let zchown_fn = lua.create_function(
        |lua, (path, owner, group): (String, String, String)| {
            let ops_table: Table =
                if let Ok(t) = lua.globals().get("__ZoiBuildOperations") {
                    t
                } else {
                    let new_t = lua.create_table()?;
                    lua.globals().set("__ZoiBuildOperations", new_t.clone())?;
                    new_t
                };
            let op = lua.create_table()?;
            op.set("op", "zchown")?;
            op.set("path", path)?;
            op.set("owner", owner)?;
            op.set("group", group)?;
            ops_table.push(op)?;
            Ok(())
        }
    )?;
    lua.globals().set("zchown", zchown_fn)?;
    Ok(())
}

/// Adds the `zsetcap` function to the Lua environment for giving a staged
/// program file capabilities.
///
/// # Errors
///
/// Returns an error if the `zsetcap` function cannot be set in the global
/// environment.
pub fn add_zsetcap(lua: &Lua) -> Result<(), mlua::Error> {
    let zsetcap_fn =
        lua.create_function(|lua, (path, capabilities): (String, String)| {
            let ops_table: Table =
                if let Ok(t) = lua.globals().get("__ZoiBuildOperations") {
                    t
                } else {
                    let new_t = lua.create_table()?;
                    lua.globals().set("__ZoiBuildOperations", new_t.clone())?;
                    new_t
                };
            let op = lua.create_table()?;
            op.set("op", "zsetcap")?;
            op.set("path", path)?;
            op.set("capabilities", capabilities)?;
            ops_table.push(op)?;
            Ok(())
        })?;
    lua.globals().set("zsetcap", zsetcap_fn)?;
    Ok(())
}

/// Adds the `zmkdir` function to the Lua environment for creating directories.
///
/// # Errors
///
/// Returns an error if the `zmkdir` function cannot be set in the global
/// environment.
pub fn add_zmkdir(lua: &Lua) -> Result<(), mlua::Error> {
    let zmkdir_fn = lua.create_function(|lua, path: String| {
        let ops_table: Table =
            if let Ok(t) = lua.globals().get("__ZoiBuildOperations") {
                t
            } else {
                let new_t = lua.create_table()?;
                lua.globals().set("__ZoiBuildOperations", new_t.clone())?;
                new_t
            };
        let op = lua.create_table()?;
        op.set("op", "zmkdir")?;
        op.set("path", path)?;
        ops_table.push(op)?;
        Ok(())
    })?;
    lua.globals().set("zmkdir", zmkdir_fn)?;
    Ok(())
}

/// Adds the `zrm` function to the Lua environment for removing files during
/// uninstallation.
///
/// # Errors
///
/// Returns an error if the `zrm` function cannot be set in the global
/// environment.
pub fn add_zrm(lua: &Lua) -> Result<(), mlua::Error> {
    let zrm_fn = lua.create_function(|lua, path: String| {
        let ops_table: Table =
            if let Ok(t) = lua.globals().get("__ZoiUninstallOperations") {
                t
            } else {
                let new_t = lua.create_table()?;
                lua.globals()
                    .set("__ZoiUninstallOperations", new_t.clone())?;
                new_t
            };
        let op = lua.create_table()?;
        op.set("op", "zrm")?;
        op.set("path", path)?;
        ops_table.push(op)?;
        Ok(())
    })?;
    lua.globals().set("zrm", zrm_fn)?;
    Ok(())
}

/// Resolves a destination path for `UTILS.FS.copy`/`move`: relative to the
/// build directory when there is one, as is otherwise.
fn resolve_output_path(lua: &Lua, path: &str) -> std::path::PathBuf {
    let p = Path::new(path);
    match super::opt_build_dir(lua) {
        Some(dir) if !p.is_absolute() => Path::new(&dir).join(p),
        _ => p.to_path_buf()
    }
}

/// Adds general filesystem utilities to the `UTILS.FS` table.
///
/// # Errors
///
/// Returns an error if the `UTILS` table cannot be found or if setting the `FS`
/// table fails.
pub fn add_fs_util(lua: &Lua) -> Result<(), mlua::Error> {
    let fs_table = lua.create_table()?;

    // Relative paths are looked up in the build directory first, then the
    // working directory.
    let exists_fn = lua.create_function(|lua, path: String| {
        Ok(super::resolve_input_path(lua, &path).exists())
    })?;
    fs_table.set("exists", exists_fn)?;

    let copy_fn =
        lua.create_function(|lua, (src, dest): (String, String)| {
            let src_path = super::resolve_input_path(lua, &src);
            let dest_path = resolve_output_path(lua, &dest);
            if src_path.is_dir() {
                utils::copy_dir_all(&src_path, &dest_path)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            } else {
                fs::copy(&src_path, &dest_path)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            }
            Ok(true)
        })?;
    fs_table.set("copy", copy_fn)?;

    let move_fn =
        lua.create_function(|lua, (src, dest): (String, String)| {
            fs::rename(
                super::resolve_input_path(lua, &src),
                resolve_output_path(lua, &dest)
            )
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            Ok(true)
        })?;
    fs_table.set("move", move_fn)?;

    let chmod_fn =
        lua.create_function(|lua, (path, mode): (String, mlua::Value)| {
            let mode = parse_mode(&mode).map_err(mlua::Error::RuntimeError)?;
            let path = super::resolve_input_path(lua, &path);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(mode))
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            }
            #[cfg(windows)]
            {
                let _ = (path, mode);
            }
            Ok(true)
        })?;
    fs_table.set("chmod", chmod_fn)?;

    let utils_table: Table = lua.globals().get("UTILS")?;
    utils_table.set("FS", fs_table)?;

    Ok(())
}

/// Adds file finding utilities to the `UTILS.FIND` table.
///
/// # Errors
///
/// Returns an error if the `UTILS` table cannot be found or if setting the
/// `FIND` table fails.
pub fn add_find_util(lua: &Lua) -> Result<(), mlua::Error> {
    let find_table = lua.create_table()?;

    let find_file_fn =
        lua.create_function(|lua, (dir, name): (String, String)| {
            let build_dir_str = super::build_dir(lua)?;
            let search_dir = Path::new(&build_dir_str).join(dir);
            for entry in WalkDir::new(search_dir) {
                let entry = entry
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                if entry.file_name().to_string_lossy() == name {
                    let path = entry.path();
                    let relative_path = path
                        .strip_prefix(Path::new(&build_dir_str))
                        .map_err(|e| {
                            mlua::Error::RuntimeError(format!(
                                "Failed to determine relative path for {}: {e}",
                                path.display()
                            ))
                        })?;
                    return Ok(Some(utils::with_forward_slashes(
                        &relative_path.to_string_lossy()
                    )));
                }
            }
            Ok(None)
        })?;
    find_table.set("file", find_file_fn)?;

    let utils_table: Table = lua.globals().get("UTILS")?;
    utils_table.set("FIND", find_table)?;

    Ok(())
}
