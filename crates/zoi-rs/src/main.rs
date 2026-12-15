//! The primary executable for the Zoi package manager.

use colored::Colorize;

/// The primary entry point for the Zoi CLI and its intelligent shims.
///
/// Multiplexing Logic:
/// Zoi uses a single binary for both the main CLI and all tool shims.
/// - If the binary is invoked as `zoi`, it runs the standard CLI.
/// - If it is invoked via a symlink (e.g. `node` -> `zoi`), it acts as a
///   "Shim".
/// - In shim mode, it dynamically resolves the correct version of the requested
///   tool based on the current project context, environment, or plugins.
fn main() {
    #[cfg(windows)]
    colored::control::set_virtual_terminal(true).ok();

    let args: Vec<String> = std::env::args().collect();
    let program_name = args
        .first()
        .and_then(|path| std::path::Path::new(path).file_name())
        .and_then(|s| s.to_str())
        .unwrap_or_default();

    if !program_name.is_empty()
        && program_name != "zoi"
        && !program_name.starts_with("zoi-")
        && !program_name.contains("target")
    {
        let plugin_manager = match zoi_cli::pkg::plugin::PluginManager::new() {
            Ok(m) => {
                let _ = m.load_all(false);
                m
            }
            Err(e) => {
                eprintln!(
                    "{}: Failed to initialize PluginManager: {}",
                    "Error".red().bold(),
                    e
                );
                std::process::exit(1);
            }
        };

        // A JIT (Just-in-Time) installation callback used by shims.
        //
        // This is a unique Zoi feature: if a shim resolves to a version that is
        // NOT currently installed (e.g. via a project's .tool-versions
        // file), Zoi doesn't just fail. Instead, it triggers this
        // callback to:
        // - Prompt the user for JIT installation.
        // - Resolve the required package and its dependency tree.
        // - Install it into the appropriate store scope.
        // - Seamlessly continue the original execution.
        let auto_install = |name: &str, version: &str| -> anyhow::Result<()> {
            let spec = format!("{name}@{version}");
            // The project's store in a project (unless its zoi.lua sets
            // `config.local = false`), the user's elsewhere: a shim runs as
            // the user, who may not be able to write the system's.
            let scope = if zoi_cli::project::config::resolve_fallback_scope()
                == zoi_cli::pkg::types::Scope::Project
            {
                zoi_cli::cli::InstallScope::Project
            } else {
                zoi_cli::cli::InstallScope::User
            };
            // The install writes to the store, so it holds the store lock
            // like `zoi install` does; it is released before the tool runs.
            let _lock = zoi_cli::lock::acquire_lock()?;
            zoi_cli::cmd::install::run(
                &[spec],
                None,
                false,
                false,
                true,
                Some(scope),
                false,
                false,
                false,
                false,
                false,
                None,
                false,
                Some(&plugin_manager),
                false,
                false,
                false,
                false,
                3,
                false,
                false,
                // A shim installs what a tool needs; it updates nothing else.
                true,
                None
            )
        };

        if let Err(e) = zoi_cli::pkg::shim::run_shim(
            program_name,
            args.get(1..).unwrap_or_default().to_vec(),
            Some(&plugin_manager),
            Some(&auto_install)
        ) {
            eprintln!("{}: {e:#}", "Shim Error".red().bold());
            std::process::exit(1);
        }
        return;
    }

    // `{:#}` prints every cause ("failed to unpack x: No space left on
    // device"), not only the outermost.
    if let Err(e) = zoi_cli::cli::run() {
        eprintln!("{}: {e:#}", "Error".red().bold());
        std::process::exit(1);
    }
}
