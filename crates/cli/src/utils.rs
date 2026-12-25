//! Utility functions for the Zoi CLI.

use std::ffi::OsString;
use std::fmt::Display;
use std::fs;
use std::io::{Write, stdin, stdout};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::anyhow;
use clap_complete::Shell;
use colored::Colorize;
use crossterm::tty::IsTty;

use crate::pkg::types::Scope;

/// Prints information with a key and value.
pub fn print_info<T: Display>(key: &str, value: T) {
    println!("{key}: {value}");
}

/// Formats a version summary with branch, status, and number.
///
/// The fields come from the `BRANCH`, `STATUS`, and `NUMBER` constants in
/// `cli.rs`, so they are ZFVM identifiers rather than long-form names. Parsing
/// through the `zfvm` crate validates them and yields the canonical spelling,
/// which means a bad `bump.sh` run shows up as a visible fallback rather than
/// a silently mangled label.
pub fn format_version_summary(
    branch: &str,
    status: &str,
    number: &str
) -> String {
    let branch_display = match zfvm::Branch::from_str(branch) {
        Ok(parsed) => parsed.as_str(),
        // Long-form names are tolerated so an un-bumped build still renders
        // something readable.
        Err(_) => match branch {
            "Production" => "Prod",
            "Development" => "Dev",
            "Special" => "Spec",
            "Public" => "Pub",
            other => other
        }
    };

    format!(
        "{} {} {}",
        format!("{branch_display}.").blue().bold().italic(),
        status,
        number,
    )
}

/// Formats a full version string including the commit hash.
///
/// This renders the ZFVM Canonical Form followed by the commit, which stands
/// in for the `[Build]` component.
pub fn format_version_full(
    branch: &str,
    status: &str,
    number: &str,
    commit: &str
) -> String {
    format!(
        "{} {}",
        format_version_summary(branch, status, number),
        commit.green()
    )
}

/// Prints information aligned with a fixed width for the key.
pub fn print_aligned_info(key: &str, value: &str) {
    let key_with_colon = format!("{key}:");
    println!("{:<18}{}", key_with_colon.cyan(), value);
}

/// Prints a warning if the package is from a non-standard repository.
pub fn print_repo_warning(repo_name: &str) {
    if crate::pkg::utils::is_mini_mode() {
        if let Ok(index) = crate::pkg::mini_resolve::fetch_registry_index()
            && let Some(pkg_info) =
                index.packages.values().find(|p| p.repo == repo_name)
        {
            let warning_message = match pkg_info.repo_type.as_str() {
                "unofficial" => Some(
                    "This package is from an unofficial repository and is not \
                     trusted."
                ),
                "community" => Some(
                    "This package is from a community repository. Use with \
                     caution."
                ),
                "test" => Some(
                    "This package is from a testing repository and may not \
                     function correctly."
                ),
                "archive" => Some(
                    "This package is from an archive repository and is no \
                     longer maintained."
                ),
                _ => None
            };

            if let Some(message) = warning_message {
                eprintln!("\n{}: {}", "NOTE".yellow().bold(), message.yellow());
            }
        }
        return;
    }

    if let Ok(db_path) = crate::pkg::resolve::get_db_root()
        && let Ok(repo_config) = crate::pkg::config::read_repo_config(&db_path)
    {
        let major_repo = repo_name.split('/').next().unwrap_or_default();
        if let Some(repo_entry) =
            repo_config.repos.iter().find(|r| r.name == major_repo)
        {
            let warning_message = match repo_entry.repo_type.as_str() {
                "unofficial" => Some(
                    "This package is from an unofficial repository and is not \
                     trusted."
                ),
                "community" => Some(
                    "This package is from a community repository. Use with \
                     caution."
                ),
                "test" => Some(
                    "This package is from a testing repository and may not \
                     function correctly."
                ),
                "archive" => Some(
                    "This package is from an archive repository and is no \
                     longer maintained."
                ),
                _ => None
            };

            if let Some(message) = warning_message {
                eprintln!("\n{}: {}", "NOTE".yellow().bold(), message.yellow());
            }
        }
    }
}

/// Every package the registries offer, for shell completion: `@repo/name`
/// from the default registry, `#handle@repo/name` from added ones, and the
/// bare `name` of packages in the active repositories (which resolve without
/// their repository, the first active repository winning). Sub-packages
/// appear as `name:sub`.
pub fn get_all_packages_for_completion() -> Vec<PackageCompletion> {
    let mut completions = Vec::new();
    let Ok(config) = crate::pkg::config::read_config() else {
        return completions;
    };

    let mut registries = Vec::new();
    if let Some(default) = &config.default_registry {
        registries.push(default.handle.clone());
    }
    for reg in &config.added_registries {
        registries.push(reg.handle.clone());
    }

    let default_handle = config.default_registry.as_ref().map(|r| &r.handle);
    // Bare names, in the order the active repositories are searched.
    let mut bare: Vec<(usize, PackageCompletion)> = Vec::new();

    for handle in registries {
        if handle.is_empty() {
            continue;
        }
        let Ok(entries) = crate::pkg::db::get_packages_for_completion(&handle)
        else {
            continue;
        };
        let is_default = default_handle == Some(&handle);
        for entry in entries {
            let sub = entry
                .sub_package
                .as_ref()
                .map_or_else(String::new, |sub| format!(":{sub}"));
            let display = if is_default {
                format!("@{}/{}{sub}", entry.repo, entry.name)
            } else {
                format!("#{}@{}/{}{sub}", handle, entry.repo, entry.name)
            };
            if is_default
                && let Some(rank) =
                    config.repos.iter().position(|r| *r == entry.repo)
            {
                bare.push((
                    rank,
                    PackageCompletion {
                        display: format!("{}{sub}", entry.name),
                        handle: handle.clone(),
                        name: entry.name.clone(),
                        repo: entry.repo.clone(),
                        description: entry.description.clone()
                    }
                ));
            }
            completions.push(PackageCompletion {
                display,
                handle: handle.clone(),
                name: entry.name,
                repo: entry.repo,
                description: entry.description
            });
        }
    }

    bare.sort_by_key(|(rank, _)| *rank);
    let mut seen = std::collections::HashSet::new();
    completions.extend(
        bare.into_iter()
            .map(|(_, completion)| completion)
            .filter(|completion| seen.insert(completion.display.clone()))
    );

    completions.sort_by(|a, b| a.display.cmp(&b.display));
    completions
}

/// Represents a package completion entry.
pub struct PackageCompletion {
    /// What the shell inserts: `@repo/name`, `#handle@repo/name` or `name`,
    /// with `:sub` for a sub-package.
    pub display: String,
    /// The handle of the registry the package is in.
    pub handle: String,
    /// The package name, without repository or sub-package.
    pub name: String,
    /// The repository name.
    pub repo: String,
    /// The package description.
    pub description: String
}

/// Creates a symlink to a file, replacing any existing file or symlink.
///
/// # Errors
///
/// Returns an error if:
/// - The existing file or symlink cannot be removed.
/// - The symlink, hard link, or file copy fails.
pub fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    if link.exists() || link.is_symlink() {
        zoi_core::utils::remove_link(link)?;
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_file(target, link).is_err()
            && fs::hard_link(target, link).is_err()
        {
            fs::copy(target, link)?;
        }
        Ok(())
    }
}

/// Checks the license of a package and prints warnings if it's not OSI-approved
/// or has issues.
pub fn check_license(license: &str) {
    if license.is_empty() {
        println!(
            "{} Package does not have a license specified.",
            "Warning:".yellow()
        );
        return;
    }

    if license.eq_ignore_ascii_case("None") {
        println!(
            "{} Package does not provide a license.",
            "Warning:".yellow()
        );
        return;
    }

    if license.eq_ignore_ascii_case("Proprietary") {
        println!(
            "{} Package is using a proprietary license.",
            "Warning:".red()
        );
        return;
    }

    if license.eq_ignore_ascii_case("Unknown") {
        println!("{} Package license is unknown.", "Warning:".red());
        return;
    }

    if is_external_license_link(license) {
        println!(
            "{} The license is available at: {}",
            "Warning:".yellow(),
            license.cyan().bold()
        );
        return;
    }

    match spdx::Expression::parse(license) {
        Ok(expr) => {
            if !expr.evaluate(|req| match req.license {
                spdx::LicenseItem::Spdx { id, .. } => id.is_osi_approved(),
                spdx::LicenseItem::Other { .. } => false
            }) {
                println!(
                    "{} License expression '{}' does not evaluate to an OSI \
                     approved license.",
                    "Warning:".yellow(),
                    license.yellow().bold()
                );
            }
        }
        Err(_) => {
            println!(
                "{} Could not parse license expression '{}'. It may not be a \
                 valid SPDX identifier.",
                "Warning:".yellow(),
                license.yellow().bold()
            );
        }
    }
}

/// Returns `true` if the license value is an external link (a URL) pointing to
/// the license text hosted elsewhere instead of an SPDX identifier.
fn is_external_license_link(license: &str) -> bool {
    let trimmed = license.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

/// Asks whether to go on with what the command was started for.
///
/// Without a terminal there is nobody to ask. Taking that as a "no" would
/// make a script's command do nothing and still succeed, so it is an error.
///
/// # Errors
///
/// Returns an error if the answer is needed and there is no terminal.
pub fn confirm_command(prompt: &str, yes: bool) -> anyhow::Result<bool> {
    // The test suite has no terminal and answers "no".
    let can_ask = stdin().is_tty() || std::env::var_os("ZOI_TEST").is_some();
    require_answer(yes, can_ask)?;
    Ok(ask_for_confirmation(prompt, yes))
}

/// Refuses a question that nobody can answer: neither `yes` nor `can_ask`.
///
/// # Errors
///
/// Returns an error naming the option that answers it.
fn require_answer(yes: bool, can_ask: bool) -> anyhow::Result<()> {
    if yes || can_ask {
        return Ok(());
    }
    Err(anyhow!(
        "This needs a confirmation, but there is no terminal to ask on. \
         Nothing was changed. Use --yes (-y) to go on without being asked."
    ))
}

/// Asks the user for confirmation with a prompt.
pub fn ask_for_confirmation(prompt: &str, yes: bool) -> bool {
    if yes {
        return true;
    }

    if std::env::var("ZOI_TEST").is_ok() || !stdin().is_tty() {
        return false;
    }

    print!("{prompt} [y/N]: ");
    let _ = stdout().flush();
    let mut input = String::new();
    // Ctrl+C is a no.
    if !zoi_core::process::wait_for_answer()
        || stdin().read_line(&mut input).is_err()
    {
        return false;
    }
    zoi_core::utils::is_yes(&input)
}

/// Escapes a string for use inside an Elvish double-quoted string literal.
///
/// Backslashes are escaped first so that escaping the double quotes
/// afterwards cannot produce double-escaped sequences.
#[cfg(any(unix, test))]
fn elvish_quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Reads the environment variable `name` of this process.
pub(crate) fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// The directory the variable `name` holds, when it is an absolute path.
fn dir_from_env(
    name: &str,
    env: &dyn Fn(&str) -> Option<OsString>
) -> Option<PathBuf> {
    env(name).map(PathBuf::from).filter(|dir| dir.is_absolute())
}

/// The directory programs keep their configuration in, on Unix:
/// `$XDG_CONFIG_HOME`, else `~/.config`. `env` reads environment variables.
pub(crate) fn config_home(
    home: &Path,
    env: &dyn Fn(&str) -> Option<OsString>
) -> PathBuf {
    dir_from_env("XDG_CONFIG_HOME", env).unwrap_or_else(|| home.join(".config"))
}

/// PowerShell's profile on Unix, in the configuration directory.
pub(crate) const POWERSHELL_PROFILE: &str =
    "powershell/Microsoft.PowerShell_profile.ps1";

/// The startup file `shell` reads, and the line that puts `bin_dir` on its
/// `PATH`. `env` reads environment variables.
#[cfg(any(unix, test))]
fn path_profile(
    shell: Shell,
    home: &Path,
    env: &dyn Fn(&str) -> Option<OsString>,
    bin_dir: &str
) -> anyhow::Result<(PathBuf, String)> {
    let export = format!("export PATH=\"{bin_dir}:$PATH\"");
    let (file, line) = match shell {
        Shell::Bash => {
            let name = if cfg!(target_os = "macos") {
                ".bash_profile"
            } else {
                ".bashrc"
            };
            (home.join(name), export)
        }
        Shell::Zsh => (
            dir_from_env("ZDOTDIR", env)
                .unwrap_or_else(|| home.to_path_buf())
                .join(".zshrc"),
            export
        ),
        Shell::Fish => (
            config_home(home, env).join("fish/config.fish"),
            format!("fish_add_path \"{bin_dir}\"")
        ),
        // Escaped, so the path is one string even with spaces, quotes or
        // backslashes in it.
        Shell::Elvish => (
            config_home(home, env).join("elvish/rc.elv"),
            format!("set paths = [ \"{}\" $paths... ]", elvish_quote(bin_dir))
        ),
        Shell::PowerShell => (
            config_home(home, env).join(POWERSHELL_PROFILE),
            format!(
                "$env:PATH = {} + [IO.Path]::PathSeparator + $env:PATH",
                zoi_core::utils::powershell_quote(bin_dir)
            )
        ),
        _ => return Err(anyhow!("Setting PATH is not supported for {shell}."))
    };
    Ok((file, line))
}

/// The comment above a line Zoi adds to a shell's startup file, by which it
/// finds the line again.
const PROFILE_MARK: &str = "# Added by Zoi";

/// What Zoi appends to a startup file to add `line`.
pub(crate) fn profile_block(line: &str) -> String {
    format!("\n{PROFILE_MARK}\n{line}\n")
}

/// `content` without the blocks [`profile_block`] makes for `line`, or
/// `None` when it has none. The rest stays byte for byte; a block whose line
/// was changed is the user's.
fn without_profile_block(content: &[u8], line: &str) -> Option<Vec<u8>> {
    let mut kept: Vec<&[u8]> = Vec::new();
    let mut found = false;
    let mut lines = content.split_inclusive(|byte| *byte == b'\n').peekable();
    while let Some(current) = lines.next() {
        let is_block = current.trim_ascii() == PROFILE_MARK.as_bytes()
            && lines
                .peek()
                .is_some_and(|next| next.trim_ascii() == line.as_bytes());
        if !is_block {
            kept.push(current);
            continue;
        }
        found = true;
        lines.next();
        // The empty line the block starts with.
        if kept.last().is_some_and(|last| last.trim_ascii().is_empty()) {
            kept.pop();
        }
    }
    found.then(|| kept.concat())
}

/// Removes the block Zoi added for `line` from the startup file `profile`,
/// and returns whether there was one. The file is replaced in one step, so
/// it is never left half written; a link to it stays a link.
///
/// # Errors
///
/// Returns an error if the file cannot be read or replaced.
pub(crate) fn remove_profile_block(
    profile: &Path,
    line: &str
) -> anyhow::Result<bool> {
    let content = match fs::read(profile) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into())
    };
    let Some(rest) = without_profile_block(&content, line) else {
        return Ok(false);
    };
    let file = profile.canonicalize()?;
    let dir = file
        .parent()
        .ok_or_else(|| anyhow!("Invalid path: {}", file.display()))?;
    let mut new = tempfile::NamedTempFile::new_in(dir)?;
    new.write_all(&rest)?;
    new.as_file().sync_all()?;
    fs::set_permissions(new.path(), fs::metadata(&file)?.permissions())?;
    new.persist(&file).map_err(|e| e.error)?;
    Ok(true)
}

/// Where the environment variables of `scope` are in the registry, opened to
/// read and change them.
///
/// # Errors
///
/// Returns an error if the key cannot be opened, or administrator privileges
/// are missing for the system's.
#[cfg(windows)]
fn open_windows_environment(scope: Scope) -> anyhow::Result<winreg::RegKey> {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE
    };

    let (root, subkey) = if scope == Scope::System {
        if !crate::pkg::utils::is_admin() {
            return Err(anyhow!(
                "Administrator privileges required to modify system PATH."
            ));
        }
        (
            HKEY_LOCAL_MACHINE,
            "System\\CurrentControlSet\\Control\\Session Manager\\Environment"
        )
    } else {
        (HKEY_CURRENT_USER, "Environment")
    };
    Ok(winreg::RegKey::predef(root)
        .open_subkey_with_flags(subkey, KEY_READ | KEY_WRITE)?)
}

/// The `Path` value in `env`, with its type: a PATH is usually
/// `REG_EXPAND_SZ`, and written back as a plain string its `%SystemRoot%`
/// entries would stop working. Empty when there is none.
///
/// # Errors
///
/// Returns an error if the value cannot be read.
#[cfg(windows)]
fn read_windows_path(
    env: &winreg::RegKey
) -> anyhow::Result<(String, winreg::enums::RegType)> {
    use winreg::types::FromRegValue;

    match env.get_raw_value("Path") {
        Ok(value) => Ok((String::from_reg_value(&value)?, value.vtype)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok((String::new(), winreg::enums::REG_EXPAND_SZ))
        }
        Err(e) => Err(e.into())
    }
}

/// Sets the `Path` value in `env` and tells running programs.
///
/// # Errors
///
/// Returns an error if the value cannot be written.
#[cfg(windows)]
fn write_windows_path(
    env: &winreg::RegKey,
    path: &str,
    vtype: winreg::enums::RegType
) -> anyhow::Result<()> {
    let bytes: Vec<u8> = path
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    env.set_raw_value(
        "Path",
        &winreg::RegValue {
            bytes: std::borrow::Cow::Owned(bytes),
            vtype
        }
    )?;
    crate::pkg::utils::broadcast_environment_change();
    Ok(())
}

/// Takes Zoi's program directory out of `PATH` again, where [`setup_path`]
/// put it for `scope`: from the startup file of `shell`, or on Windows from
/// the registry.
///
/// # Errors
///
/// Returns an error if the startup file or the registry cannot be read or
/// changed.
pub fn remove_path(scope: Scope, shell: Shell) -> anyhow::Result<()> {
    // Only the user's PATH is set up on Unix.
    if scope == Scope::Project || (scope == Scope::System && cfg!(unix)) {
        return Ok(());
    }

    #[cfg(unix)]
    {
        let home = crate::pkg::utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not find home directory."))?;
        let bin_dir = crate::pkg::utils::get_user_bin_dir()?;
        let (profile, line) = path_profile(
            shell,
            &home,
            &process_env,
            &bin_dir.to_string_lossy()
        )?;
        if remove_profile_block(&profile, &line)? {
            println!(
                "Removed {} from PATH in: {}",
                bin_dir.display(),
                profile.display()
            );
        } else {
            println!("Zoi added nothing to PATH in: {}", profile.display());
        }
    }

    #[cfg(windows)]
    {
        // The registry has one PATH for every shell.
        let _ = shell;
        let bin_dir = match scope {
            Scope::System => crate::pkg::utils::get_system_bin_dir(),
            _ => crate::pkg::utils::get_user_bin_dir()?
        };
        let bin_dir = bin_dir
            .to_str()
            .ok_or_else(|| anyhow!("Invalid path string"))?;
        let env = open_windows_environment(scope)?;
        let (path, vtype) = read_windows_path(&env)?;
        let rest: Vec<&str> = path
            .split(';')
            .filter(|entry| !entry.eq_ignore_ascii_case(bin_dir))
            .collect();
        let rest = rest.join(";");
        if rest == path {
            println!("Zoi's directory is not in your PATH.");
        } else {
            write_windows_path(&env, &rest, vtype)?;
            println!("Removed {bin_dir} from your PATH.");
        }
    }

    Ok(())
}

/// Sets up the PATH environment variable for the given scope: on Unix in the
/// startup file of `shell`, on Windows in the registry.
///
/// # Errors
///
/// Returns an error if:
/// - The home directory cannot be found for the user scope.
/// - The directory for binaries cannot be created.
/// - The shell configuration file cannot be read, created, or written to.
/// - On Windows, the registry key for environment variables cannot be opened or
///   modified.
/// - Administrator privileges are missing for system scope on Windows.
pub fn setup_path(scope: Scope, shell: Shell) -> anyhow::Result<()> {
    if scope == Scope::Project {
        return Ok(());
    }

    let zoi_bin_dir = match scope {
        Scope::User => crate::pkg::utils::get_user_bin_dir()?,
        Scope::System => crate::pkg::utils::get_system_bin_dir(),
        Scope::Project => return Ok(())
    };

    if !zoi_bin_dir.exists() {
        fs::create_dir_all(&zoi_bin_dir)?;
    }

    if scope == Scope::System && cfg!(unix) {
        println!(
            "{}",
            "System-wide installation complete. Binaries are in the system \
             PATH."
                .green()
        );
        return Ok(());
    }

    #[cfg(unix)]
    {
        use std::fs::{File, OpenOptions};
        let home = crate::pkg::utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not find home directory."))?;
        let zoi_bin_str = zoi_bin_dir.to_string_lossy();

        let (profile_file_path, line) =
            path_profile(shell, &home, &process_env, &zoi_bin_str)?;

        if !profile_file_path.exists() {
            if let Some(parent) = profile_file_path.parent() {
                fs::create_dir_all(parent)?;
            }
            File::create(&profile_file_path)?;
        }

        // Often a link into a dotfiles repository; any encoding will do for
        // the search.
        let content = fs::read(&profile_file_path)?;
        let content = String::from_utf8_lossy(&content);
        if content.contains(zoi_bin_str.as_ref()) {
            println!("Zoi bin directory is already in your shell's config.");
            return Ok(());
        }

        let mut file =
            OpenOptions::new().append(true).open(&profile_file_path)?;

        file.write_all(profile_block(&line).as_bytes())?;

        println!(
            "{} Zoi bin directory has been added to your PATH in '{}'.",
            "Success:".green(),
            profile_file_path.display()
        );
        println!(
            "Please restart your shell or run `source {}` for the changes to \
             take effect.",
            profile_file_path.display()
        );
    }

    #[cfg(windows)]
    {
        // The registry has one PATH for every shell.
        let _ = shell;

        let zoi_bin_path_str = zoi_bin_dir
            .to_str()
            .ok_or_else(|| anyhow!("Invalid path string"))?;
        let scope_name = if scope == Scope::System {
            "system"
        } else {
            "user"
        };
        let env = open_windows_environment(scope)?;
        let (current_path, vtype) = read_windows_path(&env)?;

        if current_path
            .split(';')
            .any(|p| p.eq_ignore_ascii_case(zoi_bin_path_str))
        {
            println!("Zoi bin directory is already in your PATH.");
            return Ok(());
        }

        let new_path = if current_path.is_empty() {
            zoi_bin_path_str.to_string()
        } else {
            format!("{current_path};{zoi_bin_path_str}")
        };
        write_windows_path(&env, &new_path, vtype)?;

        println!(
            "{} Zoi bin directory has been added to your {} PATH environment \
             variable.",
            "Success:".green(),
            scope_name
        );
        println!(
            "Terminals that are already open must be restarted to see the \
             change."
        );
    }

    Ok(())
}

/// Says how to reach the commands an installation put in the user's bin
/// directory, when it is not in PATH.
pub fn warn_bin_dir_not_in_path() {
    if let Ok(Some(warning)) = crate::pkg::doctor::check_path_configuration() {
        eprintln!(
            "{} {warning} Run 'zoi shell <shell>' or add it yourself to use \
             the commands just installed.",
            "Note:".yellow()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The profile and lines for `shell` in `/home/u` with `vars` set.
    fn profile(shell: Shell, vars: &[(&str, &str)]) -> (PathBuf, String) {
        let env = |name: &str| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        };
        path_profile(shell, Path::new("/home/u"), &env, "/home/u/bin")
            .expect("a supported shell")
    }

    /// The file edited is the one read by the shell asked for, whatever
    /// shell Zoi runs in.
    #[cfg(unix)]
    #[test]
    fn path_goes_to_the_file_the_shell_reads() {
        let none: &[(&str, &str)] = &[];
        let zdotdir: &[(&str, &str)] = &[("ZDOTDIR", "/dots/zsh")];
        let xdg: &[(&str, &str)] = &[("XDG_CONFIG_HOME", "/dots")];
        for (shell, vars, file) in [
            (Shell::Zsh, none, "/home/u/.zshrc"),
            (Shell::Zsh, zdotdir, "/dots/zsh/.zshrc"),
            (Shell::Fish, none, "/home/u/.config/fish/config.fish"),
            (Shell::Fish, xdg, "/dots/fish/config.fish"),
            (Shell::Elvish, xdg, "/dots/elvish/rc.elv")
        ] {
            assert_eq!(profile(shell, vars).0, Path::new(file));
        }
    }

    /// Each shell gets a line in its own syntax.
    #[test]
    fn path_lines_use_the_shells_syntax() {
        for (shell, line) in [
            (Shell::Bash, "export PATH=\"/home/u/bin:$PATH\""),
            (Shell::Fish, "fish_add_path \"/home/u/bin\""),
            (Shell::PowerShell, "$env:PATH = '/home/u/bin' + ")
        ] {
            let (_, lines) = profile(shell, &[]);
            assert!(lines.contains(line), "{shell}: {lines}");
        }
    }

    #[test]
    fn a_question_nobody_can_answer_is_an_error() {
        let error = require_answer(false, false).expect_err("nobody to ask");
        assert!(error.to_string().contains("--yes"), "{error}");
        assert!(require_answer(true, false).is_ok());
        assert!(require_answer(false, true).is_ok());
    }

    /// Removing a block leaves the file as it was before Zoi added it, and
    /// does not touch one the user changed.
    #[test]
    fn a_removed_block_leaves_the_rest_as_it_was() {
        let line = "export PATH=\"/home/u/bin:$PATH\"";
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("profile");
        // Not UTF-8, and with Windows line ends.
        let before = b"alias a=b\r\n\n# \xff\n".as_slice();
        let with_block = [before, profile_block(line).as_bytes()].concat();
        let mut longer = with_block.clone();
        longer.extend_from_slice(b"alias c=d\n");

        for (content, rest) in [
            (&with_block, before.to_vec()),
            (&longer, [before, b"alias c=d\n"].concat())
        ] {
            fs::write(&file, content).expect("profile");
            assert!(remove_profile_block(&file, line).expect("remove"));
            assert_eq!(fs::read(&file).expect("profile"), rest);
            assert!(!remove_profile_block(&file, line).expect("again"));
        }

        fs::write(&file, &with_block).expect("profile");
        assert!(!remove_profile_block(&file, "other line").expect("other"));
        assert_eq!(fs::read(&file).expect("profile"), with_block);
        let missing = dir.path().join("missing");
        assert!(!remove_profile_block(&missing, line).expect("missing"));
    }

    /// A startup file that is a link into a dotfiles repository stays one,
    /// with its permissions.
    #[cfg(unix)]
    #[test]
    fn a_linked_profile_stays_a_link() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("temp dir");
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        fs::write(&real, profile_block("x")).expect("profile");
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640))
            .expect("mode");
        std::os::unix::fs::symlink(&real, &link).expect("link");

        assert!(remove_profile_block(&link, "x").expect("remove"));
        assert!(link.is_symlink());
        assert_eq!(fs::read(&real).expect("profile"), b"");
        let mode = fs::metadata(&real).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }
}
