use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use clap::CommandFactory;
use clap_complete::{Shell, generate};
use colored::Colorize;
use zoi_core::shell_profile::{POWERSHELL_PROFILE, config_home, process_env};

use crate::cli::{Cli, SetupScope};
use crate::cmd::ephemeral::{self, CompletionLink, Part};
use crate::pkg::resolve::PackageRequest;
use crate::pkg::{install, local, plugin, types};
use crate::utils;

/// Returns the path to the completion script for a given shell and scope.
///
/// # Errors
///
/// Returns an error if the shell is not supported, a directory cannot be
/// determined, or system-wide setup is asked for without root.
pub fn get_completion_path(shell: Shell, scope: SetupScope) -> Result<PathBuf> {
    if scope == SetupScope::System {
        if !crate::pkg::utils::is_admin() {
            return Err(anyhow!(
                "System-wide installation requires root privileges. Please \
                 run with sudo or as an administrator.",
            ));
        }
        Ok(match shell {
            Shell::Bash => {
                PathBuf::from("/usr/share/bash-completion/completions/zoi")
            }
            Shell::Elvish => PathBuf::from("/usr/share/elvish/lib/zoi.elv"),
            Shell::Fish => {
                PathBuf::from("/usr/share/fish/vendor_completions.d/zoi.fish")
            }
            Shell::Zsh => PathBuf::from("/usr/share/zsh/site-functions/_zoi"),
            _ => {
                return Err(anyhow!(
                    "System-wide completion installation not supported for \
                     this shell.",
                ));
            }
        })
    } else {
        let home = dirs::home_dir()
            .ok_or_else(|| anyhow!("Home directory not found"))?;
        Ok(match shell {
            Shell::Bash => get_completions_dir(scope, "bash")?.join("zoi"),
            Shell::Zsh => home.join(".zsh/completions/_zoi"),
            Shell::Fish => get_completions_dir(scope, "fish")?.join("zoi.fish"),
            // Elvish's module directory.
            Shell::Elvish => {
                let config = if cfg!(windows) {
                    dirs::config_dir().ok_or_else(|| {
                        anyhow!("Configuration directory not found")
                    })?
                } else {
                    config_home(&home, &process_env)
                };
                config.join("elvish/lib/zoi.elv")
            }
            // Loaded from the profile (see `load_from_profile`).
            Shell::PowerShell => {
                get_completions_dir(scope, "powershell")?.join("zoi.ps1")
            }
            _ => {
                return Err(anyhow!(
                    "User-level completion installation not supported for \
                     this shell.",
                ));
            }
        })
    }
}

/// The last line of a completion script `zoi shell` installed, by which it
/// knows its own from one that came with a package.
const COMPLETION_MARK: &str = "# Installed by zoi shell";

/// Installs the completion script for a given shell and scope.
fn install_completions(
    shell: Shell,
    scope: SetupScope,
    cmd: &mut clap::Command
) -> Result<()> {
    if cfg!(windows) && scope == SetupScope::System {
        return Err(anyhow!(
            "System-wide shell setup is not supported on Windows.",
        ));
    }

    let path = get_completion_path(shell, scope)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut script_buf = Vec::new();
    generate(shell, cmd, "zoi", &mut script_buf);
    let script = post_process_completions(
        shell,
        String::from_utf8_lossy(&script_buf).to_string()
    );
    // An installed Zoi package links its own completions there: the link is
    // replaced, not the package's file behind it.
    if path.is_symlink() {
        fs::remove_file(&path)?;
    }
    let script = format!("{}\n{COMPLETION_MARK}\n", script.trim_end());
    let mut file = fs::File::create(&path)?;
    if shell == Shell::PowerShell {
        // Windows PowerShell reads a script without a mark as ANSI.
        file.write_all("\u{feff}".as_bytes())?;
    }
    file.write_all(script.as_bytes())?;
    println!("{shell} completions installed in: {}", path.display());

    if shell == Shell::PowerShell {
        for profile in powershell_profiles()? {
            if load_from_profile(&profile, &path)? {
                println!("Your profile now loads them: {}", profile.display());
            }
        }
        println!(
            "Please restart your shell or run '. $PROFILE' to activate them."
        );
    }

    if shell == Shell::Elvish && scope == SetupScope::User {
        println!("Add this to your rc.elv if it is not there: use zoi");
    }

    if shell == Shell::Zsh && scope == SetupScope::User {
        println!(
            "Ensure the directory is in your $fpath. Add this to your .zshrc \
             if it's not:"
        );
        println!(
            "  fpath=({} $fpath)",
            path.parent()
                .ok_or_else(|| anyhow!(
                    "Path should have a parent directory: {}",
                    path.display()
                ))?
                .display()
        );
    }

    Ok(())
}

/// The user's PowerShell profiles. On Windows those of PowerShell and of
/// Windows PowerShell, as each names it: the Documents folder they are in
/// can be moved (`OneDrive`).
pub(crate) fn powershell_profiles() -> Result<Vec<PathBuf>> {
    let home =
        dirs::home_dir().ok_or_else(|| anyhow!("Home directory not found"))?;
    if !cfg!(windows) {
        let config = config_home(&home, &process_env);
        return Ok(vec![config.join(POWERSHELL_PROFILE)]);
    }
    let mut profiles = Vec::new();
    for program in ["pwsh", "powershell"] {
        let Ok(output) = Command::new(program)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding = [Text.Encoding]::UTF8; $PROFILE"
            ])
            .output()
        else {
            continue;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let path = PathBuf::from(
            text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        );
        if path.is_absolute() && !profiles.contains(&path) {
            profiles.push(path);
        }
    }
    if profiles.is_empty() {
        profiles.push(
            home.join("Documents/PowerShell/Microsoft.PowerShell_profile.ps1")
        );
    }
    Ok(profiles)
}

/// The line of a PowerShell profile that loads `script`.
fn profile_line(script: &std::path::Path) -> String {
    format!(
        ". {}",
        zoi_core::utils::powershell_quote(&script.to_string_lossy())
    )
}

/// Makes a PowerShell `profile` load `script`, with one line added at its
/// end unless it is there. The script itself cannot go into the profile: it
/// starts with `using`, which PowerShell only accepts first in a file.
/// Returns whether the line was added.
///
/// # Errors
///
/// Returns an error if the profile cannot be read or written, or is in
/// UTF-16, which a line in UTF-8 would damage.
pub fn load_from_profile(
    profile: &std::path::Path,
    script: &std::path::Path
) -> Result<bool> {
    let line = profile_line(script);
    let content = match fs::read(profile) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into())
    };
    if content.starts_with(&[0xff, 0xfe]) || content.starts_with(&[0xfe, 0xff])
    {
        return Err(anyhow!(
            "Your profile '{}' is in UTF-16. Add this line to it: {line}",
            profile.display()
        ));
    }
    if String::from_utf8_lossy(&content)
        .lines()
        .any(|known| known.trim() == line)
    {
        return Ok(false);
    }
    if let Some(parent) = profile.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(profile)?;
    file.write_all(utils::profile_block(&line).as_bytes())?;
    Ok(true)
}

/// The help of the names `zoi service` takes, by which the generated script
/// for zsh is searched for them.
const SERVICE_NAMES_HELP: &str =
    " -- Installed packages, or services the service manager knows";

/// Adds package completion to a generated completion script: package
/// arguments complete from `zoi complete`, which lists packages with their
/// descriptions. Used by `zoi shell` and `zoi generate-completions` alike.
pub(crate) fn post_process_completions(
    shell: Shell,
    mut script: String
) -> String {
    match shell {
        Shell::Zsh => {
            let helper = r#"
# Packages for a package argument. `words` and `CURRENT` only cover the
# positional arguments here, so the subcommand comes from the context
# (`...:zoi-command-install:`) and the typed word from PREFIX. After `name:`
# only the sub-package is completed (compset moves `name:` aside), so no
# candidate contains a colon, which _describe would split on. Likewise after
# `name@` only the version is completed (not after the `@` of `@repo/name`
# or `#handle@`). `_zoi_cmd` is the Zoi being completed, set by _zoi.
_zoi_packages() {
    local -a entries
    local line word=$PREFIX
    local cmd=${${curcontext#*:zoi-command-}%%:*}
    local package=${PREFIX%@*}
    if [[ $PREFIX == *@* && -n $package && ( $package != \#* || $package == *@* ) ]]; then
        compset -P '*@'
    elif [[ $PREFIX == *:* ]]; then
        compset -P '*:'
    fi
    while IFS= read -r line; do
        [[ -z "$line" ]] && continue
        entries+=("$line")
    done < <("${_zoi_cmd[@]:-zoi}" complete zsh 3 zoi "$cmd" "$word" 2>/dev/null)
    _describe -t packages 'packages' entries
}

_zoi_all_packages() {
    _zoi_packages
}

_zoi_installed_packages() {
    _zoi_packages
}

# Services for `zoi service <subcommand>`, those of the user after --user.
# `words` only has the names here, so _zoi keeps the whole line in
# `_zoi_words`.
_zoi_services() {
    local -a entries typed
    local line
    [[ -n ${_zoi_words[(r)--user]} ]] && typed=(--user)
    typed=(zoi service start $typed "$PREFIX")
    while IFS= read -r line; do
        [[ -z "$line" ]] && continue
        entries+=("$line")
    done < <("${_zoi_cmd[@]:-zoi}" complete zsh ${#typed} "${typed[@]}" 2>/dev/null)
    _describe -t services 'services' entries
}
"#;
            // The command being completed (`zoi`, a path to it, or an alias
            // such as `zoi-dev`), recorded before `_arguments` narrows
            // `words`, so package completion asks that same Zoi.
            script = script.replacen(
                "\n_zoi() {\n",
                "\n_zoi() {\n    local -a _zoi_cmd _zoi_words\n    \
                 _zoi_words=(\"${words[@]}\")\n    \
                 _zoi_cmd=(${(Q)${(z)${aliases[${words[1]}]:-${words[1]}}}})\n",
                1
            );
            let mut parts = script.splitn(2, '\n');
            let header = parts.next().unwrap_or("");
            let body = parts.next().unwrap_or("");

            script = format!("{header}\n{helper}\n{body}");

            script = script
                .replace("':ALL_SOURCES: '", "':package:(_zoi_packages)'");
            script = script
                .replace("':ALL_PACKAGES: '", "':package:(_zoi_packages)'");
            script = script
                .replace("':INST_PACKAGES: '", "':package:(_zoi_packages)'");

            // Package arguments complete from `zoi complete`. They are the
            // positional arguments documented as package identifiers
            // (`PKG_SOURCE_HELP`), whose action clap leaves at `_default`.
            // Likewise the services `zoi service` takes.
            script = script
                .lines()
                .map(|line| {
                    let action = if line.contains(SERVICE_NAMES_HELP) {
                        ":_zoi_services'"
                    } else {
                        ":_zoi_packages'"
                    };
                    if (line.contains(" -- Package identifier")
                        || line.contains(SERVICE_NAMES_HELP))
                        && let Some(pos) = line.rfind(":_default'")
                    {
                        let mut line = line.to_string();
                        line.replace_range(
                            pos..pos + ":_default'".len(),
                            action
                        );
                        line
                    } else {
                        line.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            script.push('\n');
        }
        Shell::Bash => {
            let helpers = r#"
# Packages for the word being completed, as "name - description" lines when
# there are several, so bash lists them with their descriptions, and as the
# name alone when there is one.
_zoi_packages_comp() {
    # The whole word: bash splits words at characters such as ':' and '@'.
    local line=${COMP_LINE:0:COMP_POINT}
    local cur=${line##*[[:space:]]}
    local cmd=${COMP_WORDS[1]}
    local IFS=$'\n'
    # Asks the Zoi being completed (zoi, or a path to another build).
    local -a entries=( $("${COMP_WORDS[0]}" complete bash 3 zoi "$cmd" "$cur" 2>/dev/null) )
    COMPREPLY=()
    (( ${#entries[@]} == 0 )) && return 0

    # The part of the word bash already split off, which a candidate must
    # not repeat.
    local prefix="" i
    for (( i=${#cur}-1; i>=0; i-- )); do
        if [[ "$COMP_WORDBREAKS" == *"${cur:i:1}"* ]]; then
            prefix=${cur:0:i+1}
            break
        fi
    done

    local entry name desc width=0
    if (( ${#entries[@]} == 1 )); then
        name=${entries[0]%%$'\t'*}
        COMPREPLY=( "${name#"$prefix"}" )
        return 0
    fi
    for entry in "${entries[@]}"; do
        name=${entry%%$'\t'*}
        (( ${#name} > width )) && width=${#name}
    done
    for entry in "${entries[@]}"; do
        name=${entry%%$'\t'*}
        desc=${entry#*$'\t'}
        COMPREPLY+=( "$(printf '%-*s - %s' "$width" "${name#"$prefix"}" "$desc")" )
    done
}

_zoi_wrapper() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    local prev="${COMP_WORDS[COMP_CWORD-1]}"
    local cmd="${COMP_WORDS[1]}"

    # Services, after the subcommand of `zoi service`.
    if [[ ( $cmd == service || $cmd == svc ) && $COMP_CWORD -ge 3 && $cur != -* ]]; then
        case $prev in
            -n|--lines|--since) COMPREPLY=(); return 0 ;;
        esac
        local line=${COMP_LINE:0:COMP_POINT} word before="" name
        local typed=${line##*[[:space:]]}
        local -a user=()
        for word in "${COMP_WORDS[@]}"; do
            [[ $word == --user ]] && user=(--user)
        done
        # The part bash already split off, at a ':' or '@'.
        [[ $typed == *[:@]* ]] && before=${typed%"${typed##*[:@]}"}
        COMPREPLY=()
        while IFS=$'\t' read -r name _; do
            COMPREPLY+=("${name#"$before"}")
        done < <("${COMP_WORDS[0]}" complete bash $((4 + ${#user[@]})) \
            zoi service start "${user[@]}" "$typed" 2>/dev/null)
        return 0
    fi

    if [[ "$prev" == -* || "$cur" == -* || $COMP_CWORD -lt 2 ]]; then
        _zoi
        return 0
    fi

    case $cmd in
        install|i|in|add|show|exec|x|create|clone|use|tree|man|shell|\
        uninstall|un|rm|remove|mark|m|update|up|why|files|pin|unpin|downgrade|dg|rollback)
            _zoi_packages_comp
            return 0
            ;;
    esac

    _zoi
}
complete -F _zoi_wrapper zoi
"#;
            script = format!("{script}\n{helpers}");
        }
        Shell::Fish => {
            let helpers = r#"
# Packages, with their descriptions, for the package commands, from the Zoi
# being completed.
function __zoi_complete_packages
    set -l tokens (commandline -opc)
    $tokens[1] complete fish (math (count $tokens) + 1) $tokens (commandline -ct)
end
complete -c zoi -n "__fish_seen_subcommand_from install i in add show exec x create clone use tree man shell uninstall un rm remove mark m update up why files pin unpin downgrade dg rollback" -f -a "(__zoi_complete_packages)"
complete -c zoi -n "__fish_seen_subcommand_from service svc; and __fish_seen_subcommand_from start stop restart reload enable disable status logs log info block mask unblock unmask" -f -a "(__zoi_complete_packages)"
"#;
            script = format!("{script}\n{helpers}");
        }
        _ => {}
    }
    script
}

/// Runs this command again as root when `scope` needs it, and exits with its
/// status.
///
/// # Errors
///
/// Returns an error if there is no program to become root with, or it cannot
/// be started.
fn elevate_for(scope: SetupScope) -> Result<()> {
    if scope == SetupScope::System && !crate::pkg::utils::is_admin() {
        let exe = std::env::current_exe()?;
        let args: Vec<String> = std::env::args().collect();
        let escalator = crate::pkg::utils::get_privilege_escalator()
            .ok_or_else(|| {
                anyhow!(
                    "Root privileges required for system-wide setup, but \
                     neither 'sudo' nor 'doas' was found."
                )
            })?;

        let status = Command::new(escalator)
            .arg(&exe)
            .args(args.get(1..).unwrap_or(&[]))
            .status()
            .map_err(|e| anyhow!("Failed to elevate privileges: {e}"))?;
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// Takes back what [`run`] set up for `shell`: the completions, the line in
/// a PowerShell profile that loads them, and Zoi's directory on `PATH`. Only
/// what Zoi wrote goes; lines the user added are named instead.
///
/// # Errors
///
/// Returns an error if a file cannot be read, changed or removed, or if
/// root is needed and cannot be had.
pub fn remove(shell: Shell, scope: SetupScope) -> Result<()> {
    if cfg!(windows) && scope == SetupScope::System {
        return Err(anyhow!(
            "System-wide shell setup is not supported on Windows."
        ));
    }
    elevate_for(scope)?;

    println!(
        "{} Removing the setup of {}...",
        "::".bold().blue(),
        shell.to_string().cyan()
    );
    let path = get_completion_path(shell, scope)?;
    // Before the script: a profile must not load one that is gone.
    if shell == Shell::PowerShell {
        for profile in powershell_profiles()? {
            if utils::remove_profile_block(&profile, &profile_line(&path))? {
                println!(
                    "Your profile no longer loads completions: {}",
                    profile.display()
                );
            }
        }
    }
    remove_completion_script(&path)?;

    let path_scope = match scope {
        SetupScope::User => types::Scope::User,
        SetupScope::System => types::Scope::System
    };
    utils::remove_path(path_scope, shell)?;

    println!(
        "Lines you added yourself stay, such as the one running 'zoi shell \
         --hook'."
    );
    Ok(())
}

/// Removes the completion script at `path` if `zoi shell` installed it.
fn remove_completion_script(path: &std::path::Path) -> Result<()> {
    let content = match fs::read(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("No completions are installed in: {}", path.display());
            return Ok(());
        }
        Err(e) => return Err(e.into())
    };
    if path.is_symlink()
        || !content
            .trim_ascii_end()
            .ends_with(COMPLETION_MARK.as_bytes())
    {
        println!(
            "Left the completions in place, as 'zoi shell' did not install \
             them: {}",
            path.display()
        );
        return Ok(());
    }
    fs::remove_file(path)?;
    println!("Removed completions: {}", path.display());
    Ok(())
}

/// Runs the shell setup command.
///
/// # Errors
///
/// Returns an error if:
/// - Root privileges are required for system-wide setup but elevation fails.
/// - The shell completion installation fails.
/// - The system path setup fails.
pub fn run(shell: Shell, scope: SetupScope) -> Result<()> {
    elevate_for(scope)?;

    println!(
        "{} Setting up shell: {}...",
        "::".bold().blue(),
        shell.to_string().cyan()
    );

    let mut cmd = Cli::command();
    install_completions(shell, scope, &mut cmd)?;

    install_package_completions(shell, scope)?;

    println!();

    let scope_to_pass = match scope {
        SetupScope::User => types::Scope::User,
        SetupScope::System => types::Scope::System
    };
    utils::setup_path(scope_to_pass, shell)?;
    Ok(())
}

/// Returns the directory installed packages link their completions for
/// `shell` into, in `scope` (see `utils::get_completions_dir`).
fn get_completions_dir(scope: SetupScope, shell: &str) -> Result<PathBuf> {
    let scope = match scope {
        SetupScope::User => types::Scope::User,
        SetupScope::System => types::Scope::System
    };
    crate::pkg::utils::get_completions_dir(scope, shell)
}

/// Creates the directory installed packages link their completions for
/// `shell` into, and says how the shell finds them.
fn install_package_completions(shell: Shell, scope: SetupScope) -> Result<()> {
    let shell_name = match shell {
        Shell::Bash => "bash",
        Shell::Zsh => "zsh",
        Shell::Fish => "fish",
        Shell::Elvish => "elvish",
        _ => return Ok(())
    };

    let completions_dir = get_completions_dir(scope, shell_name)?;
    fs::create_dir_all(&completions_dir)?;
    println!(
        "{} Package completions are linked into: {}",
        "::".bold().blue(),
        completions_dir.display()
    );

    match (shell, scope) {
        (Shell::Zsh, SetupScope::User) => {
            let fpath_entry = completions_dir.to_string_lossy().to_string();
            println!("  Add this to your .zshrc to load them:");
            println!("  fpath=({fpath_entry:?} $fpath)");
            println!("  autoload -Uz compinit && compinit");
        }
        (Shell::Zsh, SetupScope::System) => {
            println!(
                "  zsh loads them by itself (the directory is in its default \
                 $fpath) once compinit runs."
            );
        }
        (Shell::Bash, _) => {
            println!(
                "  bash loads them by itself through bash-completion; install \
                 it if completions do not work."
            );
        }
        (Shell::Fish, _) => {
            println!("  fish loads them by itself.");
        }
        _ => {}
    }

    Ok(())
}

/// Prints the shell hook script for a given shell.
///
/// # Errors
///
/// Returns an error if the shell hook is not supported for the given shell.
pub fn print_hook(shell: Shell) -> Result<()> {
    match shell {
        Shell::Bash => {
            println!(
                r#"
_zoi_hook() {{
  local previous_exit_status=$?;
  eval "$(zoi env --export-shell bash)";
  return $previous_exit_status;
}};
if [[ ";${{PROMPT_COMMAND[*]:-}};" != *";_zoi_hook;"* ]]; then
  if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
    PROMPT_COMMAND=(_zoi_hook "${{PROMPT_COMMAND[@]}}")
  else
    PROMPT_COMMAND="_zoi_hook${{PROMPT_COMMAND:+;$PROMPT_COMMAND}}"
  fi
fi
"#
            );
        }
        Shell::Zsh => {
            println!(
                r#"
_zoi_hook() {{
  eval "$(zoi env --export-shell zsh)";
}};
typeset -ag precmd_functions;
if [[ -z "${{precmd_functions[(r)_zoi_hook]}}" ]]; then
  precmd_functions+=(_zoi_hook);
fi
"#
            );
        }
        Shell::Fish => {
            println!(
                r"
function _zoi_hook --on-variable PWD
  zoi env --export-shell fish | source
end
_zoi_hook
"
            );
        }
        _ => return Err(anyhow!("Shell hook not supported for {shell:?}"))
    }
    Ok(())
}

/// Removes plan entries for packages that are already installed.
///
/// Ephemeral environments (`zoi shell -p`, `zoi exec`) only install what is
/// missing and never modify a persistent installation. Installing over an
/// installed package would rebuild and replace its version directory without
/// updating its manifest, file index or database record (ephemeral installs
/// are not recorded), leaving the new files paired with stale records.
///
/// A node counts as installed when an installed manifest matches it on
/// registry, repo, name, sub-package, version and scope (split packages share
/// a version directory, and another scope's copy does not provide the files)
/// and its version directory exists. The installed copy is used as-is even
/// if the registry now has a newer revision of that version; a warning points
/// to `zoi update` in that case.
///
/// Returns the store version of each package kept, by its ID in `nodes`: the
/// directory its files are in (see [`node_version_dir`]).
pub fn drop_already_installed<P, N>(
    install_plan: &mut HashMap<String, install::plan::InstallAction, P>,
    nodes: &HashMap<String, install::resolver::InstallNode, N>,
    installed: &[types::InstallManifest]
) -> HashMap<String, String>
where
    P: std::hash::BuildHasher,
    N: std::hash::BuildHasher
{
    let mut kept = HashMap::new();
    install_plan.retain(|pkg_id, _| {
        let Some(node) = nodes.get(pkg_id) else {
            return true;
        };
        let ident = local::package_source_string(
            &node.registry_handle,
            &node.pkg.repo,
            &node.pkg.name,
            node.sub_package.as_deref(),
            &node.version
        );
        let Some(manifest) = installed.iter().find(|manifest| {
            manifest.scope == node.pkg.scope
                && local::installed_manifest_source(manifest) == ident
        }) else {
            return true;
        };
        // The installed build's directory, which can be another revision than
        // the registry's.
        let present = local::get_package_version_dir(
            node.pkg.scope,
            &node.registry_handle,
            &node.pkg.repo,
            &node.pkg.name,
            &manifest.store_version()
        )
        .is_ok_and(|dir| dir.exists());
        if !present {
            return true;
        }
        if manifest.revision != node.revision {
            eprintln!(
                "{}: using installed {} revision {} (the registry has \
                 revision {}); run `zoi update` to upgrade it.",
                "Warning".yellow(),
                ident,
                manifest.revision,
                node.revision
            );
        }
        kept.insert(pkg_id.clone(), manifest.store_version());
        false
    });
    kept
}

/// The nodes of a graph in the order their programs are looked up: the
/// packages asked for in `sources`, in that order, then the others by ID.
/// The first package with a program of some name provides it.
///
/// A source without a repository means the package it was resolved to, not
/// one of the same name that another source names with its repository.
pub fn nodes_by_priority<'a, S>(
    nodes: &'a HashMap<String, install::resolver::InstallNode, S>,
    sources: &[String]
) -> Vec<(&'a String, &'a install::resolver::InstallNode)>
where
    S: std::hash::BuildHasher
{
    let requested: Vec<_> = sources
        .iter()
        .map(|source| crate::pkg::resolve::parse_source_string(source).ok())
        .collect();
    let same = |asked: Option<&String>, is: &str| {
        asked.is_none_or(|asked| asked.eq_ignore_ascii_case(is))
    };
    let asks_for = |request: &PackageRequest,
                    node: &install::resolver::InstallNode| {
        request.name.eq_ignore_ascii_case(&node.pkg.name)
            && same(request.repo.as_ref(), &node.pkg.repo)
            && same(request.handle.as_ref(), &node.registry_handle)
            && (request.sub_package.is_none()
                || request.sub_package == node.sub_package)
    };
    let is_named = |node: &install::resolver::InstallNode| {
        requested
            .iter()
            .flatten()
            .any(|request| request.repo.is_some() && asks_for(request, node))
    };
    let position = |node: &install::resolver::InstallNode| {
        // A package asked for by a name it moved from matches no source.
        let unmatched = requested.len();
        if !matches!(node.reason, types::InstallReason::Direct) {
            return unmatched + 1;
        }
        requested
            .iter()
            .position(|request| {
                request.as_ref().is_some_and(|request| {
                    asks_for(request, node)
                        && (request.repo.is_some()
                            || !is_named(node)
                            // Both sources mean this one.
                            || !nodes.values().any(|other| {
                                asks_for(request, other) && !is_named(other)
                            }))
                })
            })
            .unwrap_or(unmatched)
    };
    let mut ordered: Vec<_> = nodes.iter().collect();
    ordered.sort_by_key(|(id, node)| (position(node), *id));
    ordered
}

/// The store directory the node `id` runs from: that of the installed build
/// when it was kept (`kept`, see [`drop_already_installed`]), which can be
/// another revision than the registry's.
///
/// # Errors
///
/// Returns an error if the store directory cannot be determined.
pub fn node_version_dir<S>(
    id: &str,
    node: &install::resolver::InstallNode,
    kept: &HashMap<String, String, S>
) -> Result<PathBuf>
where
    S: std::hash::BuildHasher
{
    let version = kept
        .get(id)
        .cloned()
        .unwrap_or_else(|| node.store_version());
    local::get_package_version_dir(
        node.pkg.scope,
        &node.registry_handle,
        &node.pkg.repo,
        &node.pkg.name,
        &version
    )
}

/// Enters an ephemeral shell with the given packages installed.
///
/// # Errors
///
/// Returns an error if:
/// - Dependency resolution fails.
/// - Package installation fails.
/// - Temporary directory creation fails.
/// - Symlinking binary files fails.
/// - Executing the shell command fails.
///
/// # Panics
///
/// Panics if a mutex lock is poisoned.
pub fn enter_ephemeral_shell(
    package_sources: &[String],
    run_cmd: Option<String>,
    verbose: bool,
    _plugin_manager: Option<&plugin::PluginManager>
) -> Result<()> {
    if verbose {
        println!("{} Resolving ephemeral environment...", "::".bold().blue());
    }

    // Ephemeral packages are written into the shared store, so the store
    // lock is held while they are resolved and installed. It is released
    // before the user's program runs: holding it for the lifetime of an
    // interactive session would block every other Zoi command.
    let install_lock = crate::cmd::transaction::lock_store(false)?;
    // Ctrl-C must not kill Zoi before it removed what it installed.
    let interrupts = InterruptGuard::install();
    // Nor may its messages when nobody reads them any more.
    let unattended = crate::unattended::start();

    let installed_manifests = local::get_installed_packages()?;

    // Into the user scope, whatever scope a recipe defaults to: the
    // packages are removed again afterwards, so this never needs root.
    let (graph, _non_zoi_deps) = install::resolver::resolve_dependency_graph(
        package_sources,
        Some(crate::pkg::types::Scope::User),
        false,
        true,
        // Optional dependencies only when chosen, as `zoi install` does.
        false,
        None,
        !verbose,
        None
    )?;

    // What `zoi install` checks, `zoi shell -p` checks.
    let m_check = indicatif::MultiProgress::new();
    if !verbose {
        m_check.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    }
    install::preflight::check_graph(&graph, false, &m_check)?;

    let mut install_plan =
        install::plan::create_install_plan(&graph.nodes, None, false)?;
    let kept = drop_already_installed(
        &mut install_plan,
        &graph.nodes,
        &installed_manifests
    );
    let stages = graph.toposort();
    // Takes what an earlier session left, and cleans up if anything below
    // fails.
    let guard = EphemeralGuard::new(&graph.nodes, &mut install_plan)?;

    let mut session_installed = Vec::new();

    if !install_plan.is_empty() {
        if verbose {
            println!(
                "{} Preparing {} ephemeral dependencies...",
                "::".bold().blue(),
                install_plan.len()
            );
        }
        let m = indicatif::MultiProgress::new();
        if !verbose {
            m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
        }
        let session_installed_mutex = Mutex::new(Vec::new());

        // Everything is downloaded and checked before anything is
        // installed.
        let prepared_nodes = Mutex::new(HashMap::new());
        {
            use rayon::prelude::*;
            stages.par_iter().flatten().try_for_each(
                |pkg_id| -> Result<()> {
                    let (Some(node), Some(action)) =
                        (graph.nodes.get(pkg_id), install_plan.get(pkg_id))
                    else {
                        return Ok(());
                    };
                    InterruptGuard::check()?;
                    let prepared = install::installer::prepare_node(
                        node,
                        action,
                        Some(&m),
                        None,
                        verbose,
                        false
                    )?;
                    prepared_nodes
                        .lock()
                        .map_err(|e| anyhow!("Prepared nodes poisoned: {e}"))?
                        .insert(pkg_id.clone(), prepared);
                    Ok(())
                }
            )?;
        }
        let prepared_nodes = prepared_nodes
            .into_inner()
            .map_err(|e| anyhow!("Prepared nodes poisoned: {e}"))?;
        install::compat::check_prepared(
            &graph.nodes,
            &prepared_nodes,
            &graph.host_provided
        )?;
        install::file_conflicts::check_prepared(
            prepared_nodes.iter().filter_map(|(id, prepared)| {
                Some((graph.nodes.get(id)?, prepared))
            }),
            false
        )?;

        for stage in stages {
            use rayon::prelude::*;
            stage.into_par_iter().try_for_each(|pkg_id| -> Result<()> {
                let node = graph.nodes.get(&pkg_id).ok_or_else(|| {
                    anyhow!("Package node missing from graph for '{pkg_id}'")
                })?;
                // Packages that are already installed have no plan entry.
                let Some(prepared) = prepared_nodes.get(&pkg_id) else {
                    return Ok(());
                };
                InterruptGuard::check()?;

                let manifest = install::installer::install_prepared_node(
                    node,
                    prepared,
                    Some(&m),
                    true,
                    false,
                    false,
                    verbose
                )?;

                let mut session_lock = session_installed_mutex
                    .lock()
                    .expect("failed to lock session_installed_mutex");
                session_lock.push(manifest);
                Ok(())
            })?;
        }
        session_installed = session_installed_mutex
            .into_inner()
            .expect("failed to get session_installed_mutex inner value");
    }

    InterruptGuard::check()?;
    guard.link_completions();
    let temp_dir = tempfile::Builder::new().prefix("zoi-shell-").tempdir()?;
    let temp_bin_dir = temp_dir.path().join("bin");
    fs::create_dir_all(&temp_bin_dir)?;

    for (id, node) in nodes_by_priority(&graph.nodes, package_sources) {
        let version_dir = node_version_dir(id, node, &kept)?;
        for bin_dir in store_bin_dirs(&version_dir) {
            for entry in fs::read_dir(bin_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() || path.is_symlink() {
                    let file_name = path.file_name().ok_or_else(|| {
                        anyhow!("Path has no file name: {}", path.display())
                    })?;
                    let dest = temp_bin_dir.join(file_name);
                    // A program in `bin` wins over one in `usr/bin`, and
                    // a requested package over a dependency.
                    if !dest.exists() {
                        utils::symlink_file(&path, &dest)?;
                    }
                }
            }
        }
    }

    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut new_path = temp_bin_dir.to_string_lossy().to_string();
    if let Ok(old_path) = std::env::var("PATH") {
        new_path = format!("{new_path}{sep}{old_path}");
    }

    let package_list = package_sources.join(",");

    // `SHELL` is environment-controlled, so it goes through the validated
    // resolver instead of being executed directly.
    let shell_bin = zoi_core::utils::resolve_shell_binary()?;

    let mut envs = HashMap::new();
    envs.insert("PATH".to_string(), new_path);
    envs.insert("ZOI_SHELL".to_string(), "ephemeral".to_string());
    envs.insert("IN_ZOI_SHELL".to_string(), "ephemeral".to_string());
    envs.insert("ZOI_SHELL_PACKAGES".to_string(), package_list);

    #[cfg(target_os = "linux")]
    let mut shell_command = {
        use std::path::Path;
        let sysroot = zoi_core::sysroot::get_sysroot();
        if let Some(root) = sysroot {
            if verbose {
                println!(
                    "{} Entering shell within sysroot: {}",
                    "::".bold().yellow(),
                    root.display()
                );
            }

            let extra_binds = vec![(
                temp_dir.path().to_path_buf(),
                temp_dir.path().to_path_buf()
            )];

            if let Some(cmd_str) = run_cmd {
                let args = vec!["-c".to_string(), cmd_str];
                crate::sandbox::wrap_command_in_root(
                    &root,
                    Path::new(&shell_bin),
                    &args,
                    &envs,
                    &extra_binds,
                    false
                )?
            } else {
                crate::sandbox::wrap_command_in_root(
                    &root,
                    Path::new(&shell_bin),
                    &[],
                    &envs,
                    &extra_binds,
                    false
                )?
            }
        } else if let Some(cmd_str) = run_cmd {
            if verbose {
                println!("{} Running: {}", "::".bold().blue(), cmd_str.cyan());
            }
            let mut c = if cfg!(windows) {
                Command::new("pwsh")
            } else {
                Command::new("bash")
            };
            if cfg!(windows) {
                c.arg("-Command");
            } else {
                c.arg("-c");
            }
            c.arg(&cmd_str);
            c.envs(&envs);
            c
        } else {
            if verbose {
                println!(
                    "{} Entering ephemeral shell (type 'exit' to leave)...",
                    "::".bold().green()
                );
            }
            let mut c = Command::new(&shell_bin);
            c.envs(&envs);
            c
        }
    };

    #[cfg(not(target_os = "linux"))]
    let mut shell_command = {
        if let Some(cmd_str) = run_cmd {
            if verbose {
                println!("{} Running: {}", "::".bold().blue(), cmd_str.cyan());
            }
            let mut c = if cfg!(windows) {
                Command::new("pwsh")
            } else {
                Command::new("bash")
            };
            if cfg!(windows) {
                c.arg("-Command");
            } else {
                c.arg("-c");
            }
            c.arg(&cmd_str);
            c.envs(&envs);
            c
        } else {
            if verbose {
                println!(
                    "{} Entering ephemeral shell (type 'exit' to leave)...",
                    "::".bold().green()
                );
            }
            let mut c = Command::new(&shell_bin);
            c.envs(&envs);
            c
        }
    };

    drop(install_lock);
    unattended.hand_over();
    let status = InterruptGuard::run(&mut shell_command);
    // The terminal may be gone with the program.
    let unattended = crate::unattended::start();
    let status = status?;

    guard.finish(session_installed, verbose);
    // `process::exit` runs no destructors, so everything ends here.
    drop(temp_dir);
    drop(interrupts);
    drop(unattended);

    if !status.success() {
        std::process::exit(exit_code_of(status));
    }

    Ok(())
}

/// The directories of a package's store version that hold its programs,
/// those that exist: `bin`, or the `usr/bin` a recipe staging a system
/// layout into its store has.
pub fn store_bin_dirs(version_dir: &std::path::Path) -> Vec<PathBuf> {
    ["bin", "usr/bin", "usr/local/bin", "sbin", "usr/sbin"]
        .iter()
        .map(|dir| version_dir.join(dir))
        .filter(|dir| dir.is_dir())
        .collect()
}

/// The program `name` in a package's store version: in a program directory
/// (see [`store_bin_dirs`]), else anywhere in it, as `zoi install` finds the
/// programs it makes shims for.
pub fn find_store_program(
    version_dir: &std::path::Path,
    name: &str
) -> Option<PathBuf> {
    store_bin_dirs(version_dir)
        .into_iter()
        .map(|dir| dir.join(name))
        .find(|path| zoi_core::utils::is_executable_file(path))
        .or_else(|| {
            walkdir::WalkDir::new(version_dir)
                .into_iter()
                .filter_map(std::result::Result::ok)
                .find(|entry| {
                    entry.file_name().to_string_lossy() == name
                        && zoi_core::utils::is_executable_file(entry.path())
                })
                .map(walkdir::DirEntry::into_path)
        })
}

/// Set when Zoi is interrupted while an [`InterruptGuard`] is installed.
static INTERRUPTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Set by the first Ctrl-C of an [`InterruptGuard`].
#[cfg(unix)]
static ASKED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The process ID of the program [`InterruptGuard::run`] runs, -1 while it is
/// being started, 0 without one.
#[cfg(unix)]
static PROGRAM: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);

/// Set when `SIGTERM` arrives while a program runs.
#[cfg(unix)]
static TERMINATED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Passes `SIGTERM` on to the program that runs.
#[cfg(unix)]
fn terminate_program() {
    let pid = PROGRAM.load(std::sync::atomic::Ordering::SeqCst);
    if pid > 0 {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGTERM
        );
    }
}

/// Notes that the user interrupted Zoi (see [`InterruptGuard`]).
#[cfg(unix)]
extern "C" fn note_interrupt(signal: std::os::raw::c_int) {
    use std::sync::atomic::Ordering::SeqCst;

    use nix::errno::Errno;
    use nix::sys::signal::Signal;

    let errno = Errno::last_raw();
    let is = |other: Signal| signal == other as std::os::raw::c_int;
    if PROGRAM.load(SeqCst) != 0 {
        // The terminal sent the others to the program as well.
        if is(Signal::SIGTERM) {
            TERMINATED.store(true, SeqCst);
            terminate_program();
        }
    } else {
        INTERRUPTED.store(true, SeqCst);
        // A closed terminal and `timeout` can send theirs twice.
        if is(Signal::SIGINT) || is(Signal::SIGQUIT) {
            if ASKED.swap(true, SeqCst) {
                crate::interrupt::end_by(signal);
            } else {
                crate::interrupt::tell();
            }
        }
    }
    Errno::set_raw(errno);
}

/// While alive, Ctrl-C (`SIGINT`), `SIGQUIT`, `SIGTERM` and `SIGHUP` do not
/// kill Zoi: they are noted instead, so an ephemeral session (`zoi exec`,
/// `zoi shell -p`) always removes the packages it installed. A second Ctrl-C
/// ends Zoi at once.
///
/// While the program runs ([`InterruptGuard::run`]), the terminal sends
/// Ctrl-C to it as well (it is in the same process group); the program
/// decides what to do with it, and Zoi cleans up once it has exited.
/// `SIGTERM` is only sent to Zoi, which passes it on. The signals are caught
/// by a handler rather than ignored, because an ignored signal stays ignored
/// in the programs Zoi starts; one that is ignored already is left so. During
/// the install, [`InterruptGuard::check`] turns an interruption into an
/// error, which removes what was installed.
pub struct InterruptGuard {
    /// The dispositions the signals had before, restored on drop.
    #[cfg(unix)]
    previous: Vec<(nix::sys::signal::Signal, nix::sys::signal::SigAction)>
}

impl InterruptGuard {
    /// Starts catching the signals.
    pub fn install() -> Self {
        INTERRUPTED.store(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(unix)]
        {
            use nix::sys::signal::{
                SaFlags, SigAction, SigHandler, SigSet, Signal
            };
            ASKED.store(false, std::sync::atomic::Ordering::SeqCst);
            TERMINATED.store(false, std::sync::atomic::Ordering::SeqCst);
            let action = SigAction::new(
                SigHandler::Handler(note_interrupt),
                SaFlags::SA_RESTART,
                SigSet::empty()
            );
            let mut previous = Vec::new();
            for signal in [
                Signal::SIGINT,
                Signal::SIGQUIT,
                Signal::SIGTERM,
                Signal::SIGHUP
            ] {
                // SAFETY: `note_interrupt` only uses atomics and calls that
                // are allowed in a signal handler.
                let old =
                    unsafe { crate::interrupt::catch_default(signal, &action) };
                previous.extend(old.map(|old| (signal, old)));
            }
            Self { previous }
        }
        #[cfg(not(unix))]
        Self {}
    }

    /// Runs the user's program and waits for it. Signals are for the program
    /// meanwhile.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or waited for.
    pub fn run(
        command: &mut Command
    ) -> std::io::Result<std::process::ExitStatus> {
        #[cfg(unix)]
        {
            use std::sync::atomic::Ordering::SeqCst;

            PROGRAM.store(-1, SeqCst);
            let status = command.spawn().and_then(|mut child| {
                PROGRAM.store(i32::try_from(child.id()).unwrap_or(-1), SeqCst);
                if TERMINATED.load(SeqCst) {
                    // It arrived while the program was being started.
                    terminate_program();
                }
                child.wait()
            });
            PROGRAM.store(0, SeqCst);
            status
        }
        #[cfg(not(unix))]
        command.status()
    }

    /// Whether Zoi was interrupted since the guard was installed.
    pub fn interrupted() -> bool {
        INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Fails when Zoi was interrupted, so the session stops and cleans up.
    ///
    /// # Errors
    ///
    /// Returns an error if an interrupt was received.
    pub fn check() -> Result<()> {
        if Self::interrupted() {
            return Err(anyhow!("Interrupted"));
        }
        Ok(())
    }
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        for (signal, old) in &self.previous {
            // SAFETY: restores the disposition saved by `install`.
            let _ = unsafe { nix::sys::signal::sigaction(*signal, old) };
        }
    }
}

/// The code Zoi exits with after a program that ended with `status`: its
/// own code, or `128 + signal` as shells report a program a signal ended.
pub fn exit_code_of(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status)
    {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

/// The shell-completion links (see `link_completions` in the installer) that
/// point into `version_dir`, with where they point, in the directories
/// `scope` links completions into and the legacy per-user one.
fn completion_links(
    version_dir: &std::path::Path,
    scope: types::Scope
) -> Vec<CompletionLink> {
    let Ok(shells) = fs::read_dir(version_dir.join("shell")) else {
        return Vec::new();
    };
    let mut links = Vec::new();
    for shell in shells.flatten() {
        let shell_name = shell.file_name().to_string_lossy().to_string();
        let dirs = [
            zoi_core::utils::get_completions_dir(scope, &shell_name),
            zoi_core::utils::get_legacy_user_completions_dir(&shell_name)
        ];
        for dir in dirs.into_iter().flatten() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(target) = fs::read_link(&path)
                    && target.starts_with(version_dir)
                    && !links.iter().any(|(link, _)| *link == path)
                {
                    links.push((path, target));
                }
            }
        }
    }
    links
}

/// Removes the links [`completion_links`] finds, and their directories when
/// this leaves them empty.
pub fn remove_completion_links(
    version_dir: &std::path::Path,
    scope: types::Scope
) {
    for (link, _) in completion_links(version_dir, scope) {
        let _ = fs::remove_file(&link);
        // Only succeeds when it is empty.
        if let Some(dir) = link.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
}

/// Removes the directory of a package in the store when no version is left
/// in it.
fn remove_empty_package_dir(package_dir: &std::path::Path) {
    if let Ok(mut entries) = fs::read_dir(package_dir)
        && !entries.any(|e| {
            e.as_ref().is_ok_and(|e| {
                e.file_name() != "latest" && e.file_name() != "dependents"
            })
        })
    {
        let _ = fs::remove_dir_all(package_dir);
    }
}

/// Whether the store directory `version_dir` belongs to an installed
/// package: only those have an install manifest.
fn is_installed_dir(version_dir: &std::path::Path) -> bool {
    fs::read_dir(version_dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("manifest")
                && std::path::Path::new(name.as_ref())
                    .extension()
                    .is_some_and(|ext| ext == "json" || ext == "yaml")
        })
    })
}

/// A store version directory an ephemeral session uses.
struct SessionDir {
    /// The version directory.
    dir: PathBuf,
    /// The file sessions using the directory hold a shared lock on.
    lock_path: PathBuf,
    /// That lock; the system releases it if Zoi is killed.
    lock: Option<fs::File>,
    /// What the session installs into it, when all of that can be kept for
    /// later sessions.
    parts: Option<Vec<Part>>,
    /// The links to its completions when it was kept from an earlier
    /// session, `None` when this one installs it.
    reused: Option<Vec<CompletionLink>>
}

impl SessionDir {
    /// Marks `dir` as used by this session. Called with the store lock held.
    fn acquire(dir: PathBuf, parts: Option<Vec<Part>>) -> Result<Self> {
        let locks = zoi_core::utils::get_user_state_dir()?
            .join("pkgs")
            .join("ephemeral");
        fs::create_dir_all(&locks)?;
        let lock_path =
            locks.join(format!("{}.lock", ephemeral::name_of(&dir)));
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        lock.lock_shared()?;
        Ok(Self {
            dir,
            lock_path,
            lock: Some(lock),
            parts,
            reused: None
        })
    }

    /// Ends this session's use of the directory, and tells whether another
    /// session still uses it. Called with the store lock held, so no session
    /// can start using it meanwhile.
    fn release(&mut self) -> bool {
        drop(self.lock.take());
        let Ok(file) = fs::OpenOptions::new().write(true).open(&self.lock_path)
        else {
            return false;
        };
        if file.try_lock().is_err() {
            return true;
        }
        drop(file);
        let _ = fs::remove_file(&self.lock_path);
        false
    }

    /// Whether what `installed` says the session installed here is complete
    /// and all in this directory, apart from the completion `links`. Files
    /// elsewhere would stay behind when the directory is moved.
    fn holds_everything(
        &self,
        parts: &[Part],
        installed: &[types::InstallManifest],
        links: &[CompletionLink]
    ) -> bool {
        if self.reused.is_some() {
            return true;
        }
        let links: Vec<String> = links
            .iter()
            .map(|(link, _)| {
                zoi_core::utils::tracked_path(link, types::Scope::User)
            })
            .collect();
        let mut found = 0;
        for manifest in installed {
            let dir = get_version_dir_from_manifest(manifest).ok();
            if dir.as_ref() != Some(&self.dir) {
                continue;
            }
            found += 1;
            if !manifest.installed_files.iter().all(|file| {
                file.starts_with("${pkgstore}/") || links.contains(file)
            }) {
                return false;
            }
        }
        found == parts.len()
    }

    /// Keeps the directory for later sessions, once no session uses it.
    /// Returns whether nothing is left to clean up.
    fn keep(&self, installed: &[types::InstallManifest]) -> bool {
        if is_installed_dir(&self.dir) {
            // It is the installed package's by now. What this session added
            // to it is not.
            return self.reused.is_some();
        }
        let Some(parts) = &self.parts else {
            return false;
        };
        let mut links = completion_links(&self.dir, types::Scope::User);
        if !self.holds_everything(parts, installed, &links) {
            return false;
        }
        for known in self.reused.iter().flatten() {
            if !links.contains(known) {
                links.push(known.clone());
            }
        }
        remove_completion_links(&self.dir, types::Scope::User);
        if ephemeral::put(&self.dir, parts.clone(), links).is_err() {
            return false;
        }
        if let Some(package_dir) = self.dir.parent() {
            remove_empty_package_dir(package_dir);
        }
        true
    }

    /// Removes the directory and the links into it.
    fn remove(&self) {
        remove_completion_links(&self.dir, types::Scope::User);
        if self.dir.exists() && fs::remove_dir_all(&self.dir).is_err() {
            eprintln!(
                "Warning: could not remove the ephemeral package at {}",
                self.dir.display()
            );
        }
        if let Some(package_dir) = self.dir.parent() {
            remove_empty_package_dir(package_dir);
        }
    }
}

/// Keeps track of the packages an ephemeral session installs or takes from
/// an earlier one, so that the store is left as it was when the session ends
/// ([`EphemeralGuard::finish`]) and when it stops early (a failed download
/// or install, a missing binary). What later sessions can use again is kept
/// for them (see [`ephemeral`]), the rest removed. A package that was
/// installed persistently since, or that another session still uses, stays.
pub struct EphemeralGuard {
    /// The version directories the session uses, apart from those of
    /// installed packages.
    planned: Vec<SessionDir>
}

impl EphemeralGuard {
    /// A guard for a session with the packages of `plan`, some of `nodes`.
    /// Those kept from an earlier session are put into the store and taken
    /// out of `plan`. Called with the store lock held.
    ///
    /// # Errors
    ///
    /// Returns an error if the use of a directory cannot be recorded.
    pub fn new<N, S>(
        nodes: &HashMap<String, install::resolver::InstallNode, N>,
        plan: &mut HashMap<String, install::plan::InstallAction, S>
    ) -> Result<Self>
    where
        N: std::hash::BuildHasher,
        S: std::hash::BuildHasher
    {
        // Sub-packages share a directory.
        let mut dirs: BTreeMap<PathBuf, Vec<(String, Option<Part>)>> =
            BTreeMap::new();
        for (id, action) in plan.iter() {
            let Some(node) = nodes.get(id) else {
                continue;
            };
            let dir = local::get_package_version_dir(
                node.pkg.scope,
                &node.registry_handle,
                &node.pkg.repo,
                &node.pkg.name,
                &node.store_version()
            )?;
            dirs.entry(dir)
                .or_default()
                .push((id.clone(), ephemeral::part_of(node, action)));
        }

        ephemeral::sweep();
        // Built step by step: when one fails, dropping it undoes the others.
        let mut guard = Self {
            planned: Vec::new()
        };
        for (dir, packages) in dirs {
            let parts: Option<Vec<Part>> =
                packages.iter().map(|(_, part)| part.clone()).collect();
            let mut session = SessionDir::acquire(dir, parts)?;
            session.reused = session
                .parts
                .as_ref()
                .and_then(|parts| ephemeral::take(&session.dir, parts));
            if session.reused.is_some() {
                for (id, _) in &packages {
                    plan.remove(id);
                }
            }
            guard.planned.push(session);
        }
        Ok(guard)
    }

    /// Links the completions of the packages kept from an earlier session
    /// again, as installing them did, for a shell the user types in. One in
    /// whose place something else is by now is left out.
    pub fn link_completions(&self) {
        let reused = self.planned.iter().filter_map(|dir| dir.reused.as_ref());
        for (link, target) in reused.flatten() {
            if fs::symlink_metadata(link).is_ok() || !target.is_file() {
                continue;
            }
            if let Some(dir) = link.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = zoi_core::utils::symlink_file(target, link);
        }
    }

    /// Ends the session, which installed `session_installed`.
    pub fn finish(
        mut self,
        mut session_installed: Vec<types::InstallManifest>,
        verbose: bool
    ) {
        let mut planned = std::mem::take(&mut self.planned);
        if planned.is_empty() {
            return;
        }
        let Some(_lock) = cleanup_lock() else {
            return;
        };
        let mut done = Vec::new();
        for session in &mut planned {
            if session.release() || session.keep(&session_installed) {
                done.push(session.dir.clone());
            } else if session.reused.is_some() {
                session.remove();
            }
        }
        session_installed.retain(|manifest| {
            get_version_dir_from_manifest(manifest)
                .map_or(true, |dir| !done.contains(&dir))
        });
        if session_installed.is_empty() {
            return;
        }
        match local::get_installed_packages() {
            Ok(installed) => cleanup_ephemeral_installs(
                session_installed,
                &installed,
                verbose
            ),
            Err(e) => skipped_cleanup(&e)
        }
    }
}

/// Says that packages a session installed stay in the store: leaving files
/// behind is safer than deleting them underneath another Zoi.
fn skipped_cleanup(reason: &anyhow::Error) {
    eprintln!("Warning: skipping cleanup of ephemeral packages: {reason}");
}

/// The store lock, which removing store directories needs. `None`, with a
/// warning, when another Zoi holds it for too long.
fn cleanup_lock() -> Option<crate::pkg::lock::LockGuard> {
    crate::pkg::lock::acquire_lock()
        .inspect_err(skipped_cleanup)
        .ok()
}

impl Drop for EphemeralGuard {
    fn drop(&mut self) {
        if self.planned.is_empty() {
            return;
        }
        let Some(_lock) = cleanup_lock() else {
            return;
        };
        for session in &mut self.planned {
            if session.release() || is_installed_dir(&session.dir) {
                continue;
            }
            // What this session was installing may be incomplete.
            if session.reused.is_none() || !session.keep(&[]) {
                session.remove();
            }
        }
    }
}

/// Removes the packages an ephemeral session installed.
///
/// `installed` are the packages installed persistently now. A session manifest
/// that matches one of them exactly (same package, sub-package, version and
/// scope) belongs to a persistent installation and is left alone. When another
/// persistently installed sub-package shares the version directory, only the
/// session's own store files are removed, since deleting the directory would
/// also remove that sub-package. Otherwise the version directory (and an
/// emptied package directory) is removed.
pub fn cleanup_ephemeral_installs(
    session_installed: Vec<types::InstallManifest>,
    installed: &[types::InstallManifest],
    verbose: bool
) {
    if session_installed.is_empty() {
        return;
    }
    if verbose {
        println!("{} Cleaning up ephemeral packages...", "::".bold().blue());
    }
    for manifest in session_installed {
        let ident = local::installed_manifest_source(&manifest);
        if installed.iter().any(|other| {
            other.scope == manifest.scope
                && local::installed_manifest_source(other) == ident
        }) {
            continue;
        }
        let version_dir = match get_version_dir_from_manifest(&manifest) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("Warning: failed to resolve path for {ident}: {e}");
                continue;
            }
        };

        let shares_version_dir = installed.iter().any(|other| {
            get_version_dir_from_manifest(other)
                .is_ok_and(|dir| dir == version_dir)
        });
        if shares_version_dir {
            for file in &manifest.installed_files {
                let Some(rel) = file.strip_prefix("${pkgstore}/") else {
                    continue;
                };
                let Some(path) = store_entry_path(&version_dir, rel) else {
                    continue;
                };
                // `symlink_metadata` and `remove_file` act on a final symlink
                // itself, so links are removed even when their target is
                // outside the store or already gone.
                if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir())
                    && let Err(e) = fs::remove_file(&path)
                {
                    eprintln!(
                        "Warning: failed to remove ephemeral file {}: {e}",
                        path.display()
                    );
                }
            }
            continue;
        }

        remove_completion_links(&version_dir, manifest.scope);
        if version_dir.exists()
            && let Err(e) = fs::remove_dir_all(&version_dir)
        {
            eprintln!(
                "Warning: failed to cleanup ephemeral package {ident}: {e}"
            );
        }
        if let Some(package_dir) = version_dir.parent() {
            remove_empty_package_dir(package_dir);
        }
    }
}

/// Resolves a `${pkgstore}`-relative entry inside `version_dir` without
/// following its final component.
///
/// Only the parent directories are checked against `version_dir` (with
/// symlinks resolved); the last component is appended as-is, so a symlink
/// there can be inspected and unlinked even when its target lies outside the
/// directory or no longer exists. Returns `None` for absolute paths, `..`
/// components, or parents that resolve outside `version_dir`.
fn store_entry_path(
    version_dir: &std::path::Path,
    rel: &str
) -> Option<PathBuf> {
    let rel = std::path::Path::new(rel);
    let name = rel.file_name()?;
    let parent = rel.parent().unwrap_or_else(|| std::path::Path::new(""));
    let parent_dir = zoi_core::utils::safe_join(version_dir, parent).ok()?;
    Some(parent_dir.join(name))
}

/// Returns the version directory for a given install manifest.
fn get_version_dir_from_manifest(
    manifest: &zoi_core::types::InstallManifest
) -> Result<PathBuf> {
    local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
}

/// The completion scripts.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_are_completed() {
        let script = |shell: Shell| {
            let mut script = Vec::new();
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "zoi", &mut script);
            post_process_completions(
                shell,
                String::from_utf8_lossy(&script).into_owned()
            )
        };
        let zsh = script(Shell::Zsh);
        let names: Vec<&str> = zsh
            .lines()
            .filter(|line| line.contains(SERVICE_NAMES_HELP))
            .collect();
        // start, stop, restart, reload, enable, disable, status, logs,
        // info, block and unblock.
        assert!(names.len() >= 11, "{names:?}");
        assert!(names.iter().all(|line| line.contains(":_zoi_services'")));
        assert!(script(Shell::Bash).contains("zoi service start"));
        assert!(script(Shell::Fish).contains("from service svc"));
    }
}
