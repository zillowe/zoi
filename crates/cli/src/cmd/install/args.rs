use std::path::Path;

use clap::Args;
use zoi_common::Runnable;

use crate::cli::InstallScope;
use crate::pkg::install::local_archive::{LocalArchive, Trust};
use crate::pkg::plugin::PluginManager;

/// Arguments for the `install` command.
#[derive(Args, Debug, Clone)]
pub struct InstallArgs {
    /// The package source identifier(s).
    #[arg(
        value_name = "ALL_SOURCES",
        help = "Package identifier (e.g. @repo/name, #git@repo/name, path, or \
                URL)"
    )]
    pub sources: Vec<String>,

    /// Install from a git repository (e.g. 'zillowe/hello',
    /// 'gh:zillowe/hello')
    #[arg(long, value_name = "REPO", conflicts_with = "sources")]
    pub repo: Option<String>,

    /// Install the given packages again even if they are installed, and
    /// download their archives again. What they need is left as it is; with
    /// --deps-only, that is installed again instead
    #[arg(long)]
    pub force: bool,

    /// Accept all optional dependencies
    #[arg(long)]
    pub all_optional: bool,

    /// The scope to install the package to
    #[arg(long, value_enum, conflicts_with_all = &["local", "global"])]
    pub scope: Option<InstallScope>,

    /// Install packages to the current project (alias for --scope=project)
    #[arg(long, conflicts_with = "global")]
    pub local: bool,

    /// Install packages globally for the current user (alias for --scope=user)
    #[arg(long)]
    pub global: bool,

    /// Save the package to the project's zoi.lua
    #[arg(long, conflicts_with = "deps_only")]
    pub save: bool,

    /// Install only the dependencies of the given packages, not the packages
    /// themselves
    #[arg(long, conflicts_with_all = &["save", "build_deps_only"])]
    pub deps_only: bool,

    /// Install only the build dependencies of the given packages
    #[arg(long, conflicts_with_all = &["save", "deps_only"])]
    pub build_deps_only: bool,

    /// The type of package to build if building from source (e.g. 'source',
    /// 'pre-compiled').
    #[arg(long)]
    pub r#type: Option<String>,

    /// Do not actually perform the installation, just show what would be done
    #[arg(long)]
    pub dry_run: bool,

    /// Force building from source even if a pre-compiled archive is available
    /// in the registry
    #[arg(long, short = 'b')]
    pub build: bool,

    /// Enforce zoi.lock exactly (project install only, no lockfile updates)
    #[arg(long)]
    pub frozen: bool,

    /// Explain dependency selection and install decisions
    #[arg(long)]
    pub explain: bool,

    /// Emit machine-readable install plan JSON
    #[arg(long, requires = "dry_run")]
    pub plan_json: bool,

    /// Retry failed downloads this many times (minimum 1)
    #[arg(long, default_value_t = 3)]
    pub retry: u32,

    /// Show additional install details (package origins, preflight info)
    #[arg(long, short)]
    pub verbose: bool,

    /// Use PURL (Package URL) specification for resolving packages
    #[arg(long)]
    pub purl: bool,

    /// Leave installed sub-packages of the same package at their build
    /// instead of updating them to the build being installed
    #[arg(long)]
    pub keep_siblings: bool,

    /// Install the one package archive (.zpa) given only if this is its
    /// SHA-256 digest, as `zoi package info` tells it
    #[arg(
        long,
        value_name = "DIGEST",
        requires = "sources",
        conflicts_with_all = &["save", "purl", "build", "frozen"]
    )]
    pub sha256: Option<String>,

    /// Install the archive only if it is signed by a key that is trusted
    /// here
    #[arg(long, requires = "sha256")]
    pub require_signature: bool
}

impl Runnable for InstallArgs {
    fn run(&self, yes: bool) -> anyhow::Result<()> {
        let plugin_manager = PluginManager::new()?;
        if let Err(e) = plugin_manager.load_all(yes) {
            eprintln!("Warning: Failed to load plugins: {e}");
        }
        self.run_with_plugins(yes, Some(&plugin_manager))
    }
}

impl InstallArgs {
    /// Runs the install with the plugins already loaded, so their install
    /// hooks (`on_pre_install`, `on_post_install`, `on_project_install`)
    /// fire.
    ///
    /// # Errors
    ///
    /// Returns an error if the installation fails.
    pub fn run_with_plugins(
        &self,
        yes: bool,
        plugin_manager: Option<&PluginManager>
    ) -> anyhow::Result<()> {
        // Holds the copy that is installed until that is done.
        let (sources, _copy) = match &self.sha256 {
            Some(sha256) => {
                let (source, copy) = self.looked_at(sha256)?;
                (vec![source], Some(copy))
            }
            None => (self.sources.clone(), None)
        };
        super::run(
            &sources,
            self.repo.clone(),
            self.force,
            self.all_optional,
            yes,
            self.scope,
            self.local,
            self.global,
            self.save,
            self.deps_only,
            self.build_deps_only,
            self.r#type.as_deref(),
            self.dry_run,
            plugin_manager,
            self.build,
            self.frozen,
            self.explain,
            self.plan_json,
            self.retry,
            self.verbose,
            self.purl,
            self.keep_siblings,
            None
        )
        .map(|_| ())
    }

    /// The source to install for the one archive given, which has to have the
    /// digest `sha256`, and the copy of it that is.
    ///
    /// # Errors
    ///
    /// Returns an error if it is another file, or must not be installed.
    fn looked_at(
        &self,
        sha256: &str
    ) -> anyhow::Result<(String, LocalArchive)> {
        let [source] = self.sources.as_slice() else {
            anyhow::bail!("--sha256 is for one package archive (.zpa)");
        };
        let mut copy = LocalArchive::copy(Path::new(source), Some(sha256))?;
        let about = copy.about()?;
        if self.require_signature
            && matches!(about.signature, Trust::Unproven { .. })
        {
            anyhow::bail!(
                "the file {source} is not signed by a key that is trusted \
                 here. Nothing was installed"
            );
        }
        let source = copy.named(&about)?;
        Ok((source, copy))
    }
}
