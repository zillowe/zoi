//! Hooks functionality for Zoi.
//!
//! This crate provides the logic for executing package-specific and global
//! hooks.

#[macro_use]
extern crate zoi_core;

use std::process::Command;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::process::outlive_terminal;
use zoi_core::screen::Step;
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
    /// What the live line shows of it, if there is one.
    step: Option<&'a Step>
}

impl Reporter<'_> {
    /// Prints that a hook runs. The live line shows it too.
    fn running(self, msg: &str) {
        match self.step {
            Some(step) => step.detail(msg),
            None => println!("{msg}")
        }
    }

    /// Prints what a hook that succeeded said, with `--verbose` on a
    /// terminal: most of it is routine (enabled services, rebuilt caches).
    fn said(self, label: &str, output: &std::process::Output) {
        let print = |line: String| match self.step {
            Some(step) => step.detail(line),
            None if zoi_core::screen::shows_details() => eprintln!("{line}"),
            None => {}
        };
        let (lines, left_out) = last_lines(output);
        if left_out > 0 {
            print(format!(
                "{} {}: ({left_out} earlier lines are not shown)",
                "::".bold().blue(),
                label.cyan()
            ));
        }
        for line in lines {
            print(format!("{} {}: {line}", "::".bold().blue(), label.cyan()));
        }
    }

    /// Prints what went wrong.
    fn failed(self, msg: &str) {
        match self.step {
            Some(step) => step.note(msg),
            None => println!("{msg}")
        }
    }
}

/// The longest tail of a hook's output that is shown.
const OUTPUT_LINES: usize = 20;

/// The last lines a hook printed, without colors and what moves the cursor,
/// and how many were before them.
fn last_lines(output: &std::process::Output) -> (Vec<String>, usize) {
    let mut lines: Vec<String> = [&output.stdout, &output.stderr]
        .into_iter()
        .flat_map(|text| {
            String::from_utf8_lossy(text)
                .lines()
                // What a line that is written again and again ended as.
                .filter_map(|line| line.trim_end().rsplit('\r').next())
                .map(zoi_core::screen::clean)
                .collect::<Vec<_>>()
        })
        .filter(|line| !line.trim().is_empty())
        .collect();
    let left_out = lines.len().saturating_sub(OUTPUT_LINES);
    lines.drain(..left_out);
    (lines, left_out)
}

/// Executes a list of shell commands within a specific scope.
///
/// While installing into a sysroot (`zoi system distro build`, `--root`), the
/// commands run inside that root, as global hooks already do. Run on the host
/// they would act on the host instead: bash's hook appended to the host's
/// `/etc/shells` and systemd's ran the host's `systemd-sysusers`.
///
/// With a package label (installs), one short line is printed per command and
/// the hook's own output is captured, so that it cannot tangle with the live
/// line, and shown when it is over if the hook failed, or with `--verbose`.
/// Without a label the command is echoed and its output streams through,
/// unless a live line stands for the package: then it is captured too.
fn execute_commands(
    commands: &[String],
    scope: types::Scope,
    hook_name: &str,
    reporter: Reporter<'_>
) -> Result<()> {
    let scope_str = format!("{scope:?}").to_lowercase();
    let condensed =
        reporter.label.is_none() && zoi_core::screen::is_condensed();
    let label = reporter.label.or(condensed.then_some("this package"));
    for cmd_str in commands {
        let Some(label) = label else {
            println!("> {}", cmd_str.cyan());
            let Some(mut command) = hook_command(cmd_str, &scope_str)? else {
                continue;
            };
            if !zoi_core::screen::status(&mut command)?.success() {
                return Err(anyhow!("Hook command failed: {cmd_str}"));
            }
            continue;
        };

        if !condensed {
            reporter.running(&format!(
                "  {} running {hook_name} hook for {}",
                "->".dimmed(),
                label.cyan()
            ));
        }
        let Some(mut command) = hook_command(cmd_str, &scope_str)? else {
            continue;
        };
        let output = command.output()?;
        if output.status.success() {
            reporter.said(label, &output);
            continue;
        }

        let (tail, _) = last_lines(&output);
        let mut report = format!(
            "{} {hook_name} hook for {} failed ({}):",
            "Error:".red().bold(),
            label.cyan(),
            output.status
        );
        for line in &tail {
            report.push_str("\n    ");
            report.push_str(line);
        }
        if tail.is_empty() {
            report.push_str(" no output");
        }
        reporter.failed(&report);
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
            step: None
        }
    )
}

/// Runs the specified type of hooks for `label` (e.g. `systemd:libs`),
/// telling `step` (or printing one short line per hook without one) and showing
/// a hook's output when it fails, or with `--verbose`.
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
    step: Option<&Step>
) -> Result<()> {
    run_hooks_inner(
        hooks,
        hook_type,
        scope,
        Reporter {
            label: Some(label),
            step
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

    #[cfg(unix)]
    #[test]
    fn what_a_hook_prints_becomes_whole_lines() {
        let print = |script: &str| {
            let output = std::process::Command::new("sh")
                .args(["-c", script])
                .output()
                .expect("sh runs");
            super::last_lines(&output)
        };
        let (lines, left_out) = print(
            "printf '\\033[31mred\\033[0m\\n\\n10%%\\r99%%\\r\\nno end'; \
             printf 'a warning\\n' >&2"
        );
        assert_eq!(lines, ["red", "99%", "no end", "a warning"]);
        assert_eq!(left_out, 0);
        let (lines, left_out) = print("seq 25");
        assert_eq!(lines.len(), super::OUTPUT_LINES);
        assert_eq!(lines.first().map(String::as_str), Some("6"));
        assert_eq!(left_out, 5);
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
