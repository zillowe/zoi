use clap::Args;
use zoi_common::Runnable;

use crate::cli::InstallScope;
use crate::pkg::plugin::PluginManager;

/// Arguments for the `uninstall` command.
#[derive(Args, Debug, Clone)]
pub struct UninstallArgs {
    /// The package identifier(s).
    #[arg(
        value_name = "INST_PACKAGES",
        required = true,
        help = "Package identifier (e.g. @repo/name, path, or URL)"
    )]
    pub packages: Vec<String>,

    /// The scope to uninstall the package from
    #[arg(long, value_enum, conflicts_with_all = &["local", "global"])]
    pub scope: Option<InstallScope>,

    /// Uninstall packages from the current project (alias for --scope=project)
    #[arg(long, conflicts_with = "global")]
    pub local: bool,

    /// Uninstall packages globally for the current user (alias for
    /// --scope=user)
    #[arg(long)]
    pub global: bool,

    /// Remove the package from the project's zoi.lua
    #[arg(long)]
    pub save: bool,

    /// Also remove the dependencies nothing else needs any more (the
    /// default, unless `clean_requirements_on_remove` is off)
    #[arg(short, long)]
    pub recursive: bool,

    /// Keep the dependencies nothing else needs any more (`zoi autoremove`
    /// removes them later)
    #[arg(long, alias = "noautoremove", conflicts_with = "recursive")]
    pub keep_deps: bool,

    /// Also remove packages the system may not work without (the base system,
    /// Zoi itself, the running kernel, `protected_packages`)
    #[arg(long)]
    pub remove_protected: bool,

    /// Do not actually uninstall, just show what would be done
    #[arg(long)]
    pub dry_run: bool,

    /// Explain uninstall decisions (dependency impact and safety blocks)
    #[arg(long)]
    pub explain: bool,

    /// Emit machine-readable uninstall plan JSON
    #[arg(long, requires = "dry_run")]
    pub plan_json: bool,

    /// Print what is done to each package, also on a terminal
    #[arg(long)]
    pub verbose: bool
}

impl Runnable for UninstallArgs {
    fn run(&self, yes: bool) -> anyhow::Result<()> {
        let plugin_manager = PluginManager::new()?;
        if let Err(e) = plugin_manager.load_all(yes) {
            eprintln!("Warning: Failed to load plugins: {e}");
        }
        self.run_with_plugins(yes, Some(&plugin_manager))
    }
}

/// The `clean_requirements_on_remove` setting: on unless the configuration
/// turns it off or cannot be read.
pub(crate) fn cleans_requirements() -> bool {
    crate::pkg::config::read_config()
        .ok()
        .is_none_or(|c| c.clean_requirements_on_remove)
}

impl UninstallArgs {
    /// Whether this uninstall also removes the dependencies nothing needs
    /// any more: `--recursive` and `--keep-deps` decide, else the
    /// `clean_requirements_on_remove` setting (on unless the configuration
    /// cannot be read).
    fn removes_unneeded_deps(&self) -> bool {
        if self.keep_deps {
            return false;
        }
        self.recursive || cleans_requirements()
    }

    /// Runs the uninstall with the plugins already loaded, so their
    /// uninstall hooks fire.
    ///
    /// # Errors
    ///
    /// Returns an error if the uninstallation fails.
    pub fn run_with_plugins(
        &self,
        yes: bool,
        plugin_manager: Option<&PluginManager>
    ) -> anyhow::Result<()> {
        if self.verbose {
            zoi_core::screen::show_details();
        }
        crate::pkg::uninstall::protected::set_allowed(self.remove_protected);
        super::run(
            &self.packages,
            self.scope,
            self.local,
            self.global,
            self.save,
            yes,
            self.removes_unneeded_deps(),
            plugin_manager,
            self.explain,
            self.plan_json,
            self.dry_run
        )
    }
}
