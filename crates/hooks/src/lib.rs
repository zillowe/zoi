//! Hooks functionality for Zoi.
//!
//! This crate provides the logic for executing package-specific and global
//! hooks.

use std::process::Command;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::process::outlive_terminal;
use zoi_core::types::{self, Hooks, PlatformOrStringVec};
use zoi_core::utils;

/// Manages system-wide "Global Transaction Hooks".
pub mod global;

/// The type of hook being executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookType {
    /// Runs before a package is installed.
    PreInstall,
    /// Runs after a package is installed.
    PostInstall,
    /// Runs before a package is upgraded.
    PreUpgrade,
    /// Runs after a package is upgraded.
    PostUpgrade,
    /// Runs before a package is removed.
    PreRemove,
    /// Runs after a package is removed.
    PostRemove
}

/// How a hook run is reported.
#[derive(Clone, Copy)]
struct Reporter<'a> {
    /// The package the hooks belong to, e.g. `bash` or `systemd:libs`.
    label: Option<&'a str>,
    /// The progress bar to print above, if one is active.
    pb: Option<&'a indicatif::ProgressBar>
}

impl Reporter<'_> {
    /// Prints a line above the progress bars, or plainly without them.
    fn line(self, msg: &str) {
        match self.pb {
            Some(pb) => pb.println(msg),
            None => println!("{msg}")
        }
    }
}

/// The longest tail of a failed hook's output that is shown.
const FAILED_OUTPUT_LINES: usize = 20;

/// Executes a list of shell commands within a specific scope.
///
/// While installing into a sysroot (`zoi system distro build`, `--root`), the
/// commands run inside that root, as global hooks already do. Run on the host
/// they would act on the host instead: bash's hook appended to the host's
/// `/etc/shells` and systemd's ran the host's `systemd-sysusers`.
///
/// With a package label (installs), one short line is printed per command and
/// the hook's own output is captured, then shown only if it fails, so it
/// cannot tangle with the progress bars. Without one, the old behaviour is
/// kept: the command is echoed and its output streams through.
fn execute_commands(
    commands: &[String],
    scope: types::Scope,
    hook_name: &str,
    reporter: Reporter<'_>
) -> Result<()> {
    let scope_str = format!("{scope:?}").to_lowercase();
    for cmd_str in commands {
        let Some(label) = reporter.label else {
            println!("> {}", cmd_str.cyan());
            let Some(mut command) = hook_command(cmd_str, &scope_str)? else {
                continue;
            };
            if !command.status()?.success() {
                return Err(anyhow!("Hook command failed: {cmd_str}"));
            }
            continue;
        };

        reporter.line(&format!(
            "  {} running {hook_name} hook for {}",
            "->".dimmed(),
            label.cyan()
        ));
        let Some(mut command) = hook_command(cmd_str, &scope_str)? else {
            continue;
        };
        let output = command.output()?;
        if output.status.success() {
            continue;
        }

        let mut combined = String::from_utf8_lossy(&output.stdout).to_string();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        let lines: Vec<&str> = combined.lines().collect();
        let tail = lines
            .get(lines.len().saturating_sub(FAILED_OUTPUT_LINES)..)
            .unwrap_or_default();
        let mut report = format!(
            "{} {hook_name} hook for {} failed ({}):",
            "Error:".red().bold(),
            label.cyan(),
            output.status
        );
        for line in tail {
            report.push_str("\n    ");
            report.push_str(line);
        }
        if tail.is_empty() {
            report.push_str(" no output");
        }
        reporter.line(&report);
        return Err(anyhow!("{hook_name} hook for '{label}' failed"));
    }
    Ok(())
}

/// Builds the command that runs one hook, or `None` if it cannot run (a
/// sysroot without a shell yet). It finishes even when the terminal is
/// closed or Ctrl+C is typed: Zoi finishes the package as well.
#[cfg_attr(
    not(target_os = "linux"),
    allow(clippy::unnecessary_wraps, reason = "only a sysroot can fail")
)]
fn hook_command(cmd_str: &str, scope_str: &str) -> Result<Option<Command>> {
    #[cfg(target_os = "linux")]
    if let Some(root) = zoi_core::sysroot::get_sysroot() {
        let has_bash = root.join("bin/bash").exists()
            || root.join("usr/bin/bash").exists();
        if !has_bash {
            eprintln!(
                "{}: skipping hook in {}: the target has no /bin/bash yet.",
                "Warning".yellow().bold(),
                root.display()
            );
            return Ok(None);
        }
        let mut envs = std::collections::HashMap::new();
        envs.insert("ZOI_SCOPE".to_string(), scope_str.to_string());
        envs.insert(
            "PATH".to_string(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_string()
        );
        return zoi_sandbox::wrap_command_in_root(
            &root,
            std::path::Path::new("/bin/bash"),
            &["-c".to_string(), cmd_str.to_string()],
            &envs,
            &[],
            false
        )
        .map(|mut command| {
            outlive_terminal(&mut command);
            Some(command)
        });
    }

    let mut command = if cfg!(target_os = "windows") {
        let mut c = Command::new("pwsh");
        c.arg("-Command").arg(cmd_str);
        c
    } else {
        let mut c = Command::new("bash");
        c.arg("-c").arg(cmd_str);
        c
    };
    outlive_terminal(command.env("ZOI_SCOPE", scope_str));
    Ok(Some(command))
}

/// Runs the specified type of hooks for a package.
///
/// # Arguments
///
/// * `hooks` - The hooks configuration from the package.
/// * `hook_type` - The type of hook to run.
/// * `scope` - The installation scope (System, User, or Project).
///
/// # Errors
///
/// Returns an error if getting the current platform or executing a hook command
/// fails.
pub fn run_hooks(
    hooks: &Hooks,
    hook_type: HookType,
    scope: types::Scope
) -> Result<()> {
    run_hooks_inner(
        hooks,
        hook_type,
        scope,
        Reporter {
            label: None,
            pb: None
        }
    )
}

/// Runs the specified type of hooks for `label` (e.g. `systemd:libs`),
/// printing one short line per hook above `pb` and showing a hook's output
/// only when it fails.
///
/// # Errors
///
/// Returns an error if getting the current platform or executing a hook
/// command fails.
pub fn run_hooks_for(
    hooks: &Hooks,
    hook_type: HookType,
    scope: types::Scope,
    label: &str,
    pb: Option<&indicatif::ProgressBar>
) -> Result<()> {
    run_hooks_inner(
        hooks,
        hook_type,
        scope,
        Reporter {
            label: Some(label),
            pb
        }
    )
}

/// Picks a platform map's commands for `platform` (`linux-amd64`): the
/// exact platform first, then its OS (`linux`), then `default`.
fn select_platform_commands<'a, V>(
    platform_map: &'a std::collections::HashMap<String, V>,
    platform: &str
) -> Option<&'a V> {
    let os = platform.split('-').next().unwrap_or(platform);
    platform_map
        .get(platform)
        .or_else(|| platform_map.get(os))
        .or_else(|| platform_map.get("default"))
}

/// Selects the commands for `hook_type` and runs them.
fn run_hooks_inner(
    hooks: &Hooks,
    hook_type: HookType,
    scope: types::Scope,
    reporter: Reporter<'_>
) -> Result<()> {
    let platform = utils::get_platform()?;

    let (hook_name, commands_to_run) = match hook_type {
        HookType::PreInstall => ("pre-install", &hooks.pre_install),
        HookType::PostInstall => ("post-install", &hooks.post_install),
        HookType::PreUpgrade => ("pre-upgrade", &hooks.pre_upgrade),
        HookType::PostUpgrade => ("post-upgrade", &hooks.post_upgrade),
        HookType::PreRemove => ("pre-remove", &hooks.pre_remove),
        HookType::PostRemove => ("post-remove", &hooks.post_remove)
    };

    if let Some(platform_or_string_vec) = commands_to_run {
        let cmds = match platform_or_string_vec {
            PlatformOrStringVec::StringVec(cmds) => Some(cmds),
            PlatformOrStringVec::Platform(platform_map) => {
                select_platform_commands(platform_map, &platform)
            }
        };
        if let Some(cmds) = cmds {
            execute_commands(cmds, scope, hook_name, reporter)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::select_platform_commands;

    /// A hook is not ended by closing the terminal or by Ctrl+C.
    #[cfg(target_os = "linux")]
    #[test]
    fn hooks_outlive_the_terminal() {
        // Fails unless SIGHUP and SIGINT, bits 0 and 1, are ignored.
        let check = "mask=$(sed -n 's/^SigIgn:[[:space:]]*//p' \
                     /proc/self/status); [ $((0x$mask & 3)) -eq 3 ]";
        let hooks = zoi_core::types::Hooks {
            post_install: Some(super::PlatformOrStringVec::StringVec(vec![
                check.to_string(),
            ])),
            ..Default::default()
        };
        let scope = zoi_core::types::Scope::User;
        let hook = super::HookType::PostInstall;
        super::run_hooks(&hooks, hook, scope).expect("streaming");
        super::run_hooks_for(&hooks, hook, scope, "pkg", None)
            .expect("captured");
    }

    #[test]
    fn a_platform_map_falls_back_to_the_os_then_default() {
        let map: HashMap<String, u8> =
            [("linux".to_string(), 1), ("default".to_string(), 2)].into();
        assert_eq!(select_platform_commands(&map, "linux-amd64"), Some(&1));
        assert_eq!(select_platform_commands(&map, "macos-arm64"), Some(&2));
        let exact: HashMap<String, u8> =
            [("linux-amd64".to_string(), 0), ("linux".to_string(), 1)].into();
        assert_eq!(select_platform_commands(&exact, "linux-amd64"), Some(&0));
        assert_eq!(select_platform_commands(&exact, "windows-amd64"), None);
    }
}
