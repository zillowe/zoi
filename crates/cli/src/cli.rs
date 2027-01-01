use std::path::PathBuf;

use clap::builder::styling;
use clap::{
    ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand, ValueHint
};
use clap_complete::{Shell, generate};
use colored::Colorize;

use crate::cmd;
use crate::pkg::lock;

/// The ZFVM branch identifier of the current build (Prod, Dev, Spec, Pub).
///
/// This is the identifier, not the long-form name: the ZFVM Canonical Form is
/// `Prod Beta 1.2.3`, never `Production Beta 1.2.3`. Long-form names are for
/// display only and are mapped in `utils::format_version_summary`.
///
/// Updated by `scripts/bump.sh`, not by hand.
const BRANCH: &str = "Prod";

/// The ZFVM status of the current build (Pre-Alpha, Alpha, Beta, RC, Release).
///
/// Updated by `scripts/bump.sh`, not by hand.
const STATUS: &str = "Release";

/// The core version of the current build, as `X.Y.Z`.
///
/// Updated by `scripts/bump.sh`, not by hand.
const NUMBER: &str = "1.44.0";
/// Help text for package source identifiers.
const PKG_SOURCE_HELP: &str =
    "Package identifier (e.g. @repo/name, #git@repo/name, path, or URL)";

/// Custom help template for the main CLI showing categorized subcommands with
/// consistent styling.
const MAIN_HELP_TEMPLATE: &str = "\
{before-help}{about-with-newline}
{usage-heading} {usage}

\x1b[1;33mPackage Management:\x1b[0m
  \x1b[32minstall, i, add\x1b[0m     Installs one or more packages from a \
                                  name, local file, URL, or git repo
  \x1b[32muninstall, un, rm\x1b[0m   Uninstalls one or more packages \
                                  previously installed by Zoi
  \x1b[32mupdate, up\x1b[0m          Updates one or more packages to their \
                                  latest versions
  \x1b[32mdowngrade, dg\x1b[0m       Downgrade a package to a specific version \
                                  from local cache or store
  \x1b[32mrollback\x1b[0m            Rollback a package to the previously \
                                  installed version
  \x1b[32mautoremove\x1b[0m          Removes packages installed as \
                                  dependencies that are no longer needed
  \x1b[32mmark, m\x1b[0m             Modify the installation reason of a \
                                  package
  \x1b[32mpin\x1b[0m                 Lock a package's version, hold it to a \
                                  range, or forbid it
  \x1b[32munpin\x1b[0m               Unpin a package, allowing it to be updated
  \x1b[32mprotect\x1b[0m             Keep packages of the system from being \
                                  removed, or list those that are
  \x1b[32munprotect\x1b[0m           Let protected packages be removed again

\x1b[1;33mQuery & Inspection:\x1b[0m
  \x1b[32msearch, s\x1b[0m           Searches for packages by name, \
                                  description, files, or tags
  \x1b[32mshow\x1b[0m                Shows detailed information about a package
  \x1b[32mlist, ls\x1b[0m            Lists installed or all available packages
  \x1b[32mfiles\x1b[0m               List all files owned by a package
  \x1b[32mowner, owns\x1b[0m         Find which package owns a file
  \x1b[32mprovides\x1b[0m            Find which package provides a specific \
                                  command or file
  \x1b[32mtree, deps\x1b[0m          Visualize the dependency tree of a package
  \x1b[32mwhy\x1b[0m                 Explains why a package is installed
  \x1b[32mman\x1b[0m                 Shows a manual page by package or name
  \x1b[32mhistory\x1b[0m             Shows the history of package operations
  \x1b[32maudit\x1b[0m               Audit installed or all packages for \
                                  security vulnerabilities

\x1b[1;33mDevelopment & Execution:\x1b[0m
  \x1b[32mexec, x\x1b[0m             Execute a package binary directly with \
                                  its dependencies resolved
  \x1b[32mshell\x1b[0m               Enter an ephemeral environment or manage \
                                  shell completions
  \x1b[32mdev, develop\x1b[0m        Enter a development shell for the current \
                                  project
  \x1b[32mrun\x1b[0m                 Execute a command defined in a local \
                                  zoi.lua file
  \x1b[32menv\x1b[0m                 Manage and set up project environments \
                                  from a local zoi.lua file
  \x1b[32minit\x1b[0m                Create a zoi.lua project file in the \
                                  current directory
  \x1b[32mcreate\x1b[0m              Create an application using a package \
                                  template
  \x1b[32malt\x1b[0m                 Inspect and choose alternative \
                                  implementations
  \x1b[32mservice, svc\x1b[0m        Start, stop and show services, of \
                                  packages or the system

\x1b[1;33mPackaging & Registries:\x1b[0m
  \x1b[32mpackage, pkg\x1b[0m        Build, bundle, test, verify, and migrate \
                                  Zoi packages
  \x1b[32mregistry, reg\x1b[0m       Manage and author Zoi registries
  \x1b[32mrepo\x1b[0m                Manage package repositories
  \x1b[32msync, sy\x1b[0m            Downloads or updates package databases \
                                  from remote repositories
  \x1b[32mclone\x1b[0m               Clones the git repository of a package
  \x1b[32mdownload, dl\x1b[0m        Downloads a package archive or source \
                                  bundle
  \x1b[32mpgp\x1b[0m                 Manage PGP keys for package signature \
                                  verification
  \x1b[32mhelper\x1b[0m              Helper commands for various tasks

\x1b[1;33mSystem & Storage:\x1b[0m
  \x1b[32mdoctor\x1b[0m              Checks for common issues and provides \
                                  actionable suggestions
  \x1b[32mupgrade, ug\x1b[0m         Upgrades the Zoi binary to the latest \
                                  version
  \x1b[32mconfig\x1b[0m              Show or change Zoi's settings
  \x1b[32mcache\x1b[0m               Manage Zoi's local cache and download \
                                  mirrors
  \x1b[32mtransaction, tx\x1b[0m     Inspect recorded transactions and undo \
                                  operations
  \x1b[32mextension, ext\x1b[0m      Manage Zoi extensions
  \x1b[32mtelemetry\x1b[0m           Manage telemetry settings (opt-in \
                                  analytics)
  \x1b[32msystem\x1b[0m              Manage the underlying ZoiOS system (ZoiOS \
                                  only)
  \x1b[32mhome\x1b[0m                Manage declarative user environments \
                                  (home.lua)

\x1b[1;33mGeneral:\x1b[0m
  \x1b[32minfo\x1b[0m                Displays detected operating system and \
                                  architecture information
  \x1b[32mversion, v\x1b[0m          Prints concise version and build \
                                  information
  \x1b[32mabout\x1b[0m               Shows detailed application information \
                                  and credits

{options}{after-help}";

/// Zoi - The Advanced Package Manager & Environment Orchestrator.
///
/// Part of the Zillowe Development Suite (ZDS), Zoi is designed to streamline
/// your development workflow by managing tools and project environments.
#[derive(Parser)]
#[command(name = "zoi", author, about, long_about = None, disable_version_flag = true,
    trailing_var_arg = true,
    color = ColorChoice::Auto,
    arg_required_else_help = true,
    help_template = MAIN_HELP_TEMPLATE
)]
pub struct Cli {
    /// The subcommand to execute.
    #[command(subcommand)]
    command: Option<Commands>,

    /// Print detailed version information.
    #[arg(
        short = 'v',
        long = "version",
        help = "Print detailed version information"
    )]
    version_flag: bool,

    /// Automatically answer yes to all prompts.
    #[arg(
        short = 'y',
        long,
        help = "Automatically answer yes to all prompts",
        global = true
    )]
    yes: bool,

    /// Operate on a different root directory.
    #[arg(
        long = "root",
        help = "Operate on a different root directory",
        global = true,
        value_hint = ValueHint::DirPath
    )]
    pub root: Option<std::path::PathBuf>,

    /// Do not attempt to connect to the network.
    #[arg(
        long = "offline",
        help = "Do not attempt to connect to the network",
        global = true
    )]
    pub offline: bool,

    /// Leave out recommended packages and supplements.
    #[arg(
        long = "no-recommends",
        help = "Leave out recommended packages and supplements",
        global = true
    )]
    pub no_recommends: bool,

    /// Files that may be overwritten although they are not the package's.
    #[arg(
        long = "overwrite",
        value_name = "GLOB",
        help = "Let packages overwrite files matching this pattern that \
                belong to another package or to none (--yes does not); \
                repeatable",
        global = true
    )]
    pub overwrite: Vec<String>,

    /// Known security problems that packages may be installed with.
    #[arg(
        long = "accept-advisory",
        value_name = "ID",
        help = "Install packages with this known security problem without \
                asking (--yes does not); 'all' for every one; repeatable",
        global = true
    )]
    pub accept_advisory: Vec<String>,

    /// The file descriptor to write the progress to, for programs.
    #[cfg(unix)]
    #[arg(
        long = "progress-fd",
        value_name = "FD",
        help = "Write the progress and outcome as JSON lines to this open \
                file descriptor, for programs that run Zoi; with 1, messages \
                go to standard error",
        global = true
    )]
    pub progress_fd: Option<i32>,

    /// Pick a dependency in the options groups that list it.
    #[arg(
        long = "choose",
        value_name = "PACKAGE",
        help = "Pick this dependency in any options group that lists it (by \
                name, source or dependency string); repeatable",
        global = true
    )]
    pub choose: Vec<String>,

    /// Install an optional dependency.
    #[arg(
        long = "with",
        value_name = "PACKAGE",
        help = "Also install this optional dependency of the packages to \
                install (by name, source or dependency string); repeatable",
        global = true
    )]
    pub with: Vec<String>,

    /// Additional directory to search for .zpa archives.
    #[arg(
        long = "pkg-dir",
        help = "Additional directory to search for .zpa archives",
        global = true,
        value_hint = ValueHint::DirPath
    )]
    /// Additional directory to search for .zpa archives.
    pub pkg_dirs: Vec<std::path::PathBuf>,

    /// Install offline from an offline package set (or a folder of
    /// archives).
    // The identifier must not be that of an argument of a subcommand, such
    // as the archives of `package lint`: clap copies a global argument's
    // value into any argument with the same one, and mismatched types panic.
    #[arg(
        id = "offline_archives",
        long = "archives",
        value_name = "DIR",
        help = "Install offline from DIR: an offline package set (zoi sync \
                --output, zoi download --deps), whose verified database is \
                used, or a folder of .zpa archives",
        global = true,
        value_hint = ValueHint::DirPath
    )]
    pub archives: Option<std::path::PathBuf>
}

/// The target scope for system-level operations.
#[derive(clap::ValueEnum, Clone, Debug, Copy, PartialEq, Eq)]
pub enum SetupScope {
    /// The current user's scope.
    User,
    /// The system-wide scope.
    System
}

/// The target scope for package installation.
#[derive(clap::ValueEnum, Clone, Debug, Copy)]
pub enum InstallScope {
    /// The current user's scope.
    User,
    /// The system-wide scope.
    System,
    /// The current project's scope.
    Project
}

/// Prints `value` for a program to read.
fn print_json(value: &serde_json::Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// What `zoi doctor --fix` does something about.
#[derive(clap::ValueEnum, Clone, Debug, Copy, PartialEq, Eq)]
pub enum DoctorFix {
    /// Forget packages that others are kept for but that are not installed
    GhostDependents
}

impl From<InstallScope> for crate::pkg::types::Scope {
    fn from(scope: InstallScope) -> Self {
        match scope {
            InstallScope::User => Self::User,
            InstallScope::System => Self::System,
            InstallScope::Project => Self::Project
        }
    }
}

/// Subcommands for `zoi alt`, which manages alternative implementations.
///
/// Separate from the main command enum because `Alt` carries its own
/// subcommand tree, and clap needs the nested variant declared here.
#[derive(Subcommand)]
pub enum AltCommand {
    /// List every registered alternative
    #[command(alias = "ls")]
    List {
        /// Show each group's candidates and their owners
        #[arg(short, long)]
        verbose: bool
    },
    /// Show one alternative in detail
    Get {
        /// Name of the alternative, e.g. awk
        name: String
    },
    /// Select an implementation for an alternative
    Set {
        /// Name of the alternative, e.g. awk
        name: String,
        /// Path of the implementation to select, e.g. /usr/bin/mawk
        path: String
    },
    /// Return to selecting the highest-priority implementation
    Auto {
        /// Name of the alternative, e.g. awk
        name: String
    },
    /// Remove one implementation from an alternative
    Remove {
        /// Name of the alternative, e.g. awk
        name: String,
        /// Path of the implementation to remove
        path: String
    }
}

/// The available subcommands for Zoi.
#[derive(Subcommand)]
enum Commands {
    /// Generates shell completion scripts
    #[command(hide = true)]
    GenerateCompletions {
        /// The shell to generate completions for
        #[arg(value_enum)]
        shell: Shell
    },

    /// Dynamic shell completions (internal use)
    #[command(hide = true)]
    Complete(CompleteArgs),

    /// Prints concise version and build information
    #[command(
        alias = "v",
        long_about = "Displays the version number, build status, branch, and \
                      commit hash. This is the same output provided by the -v \
                      and --version flags."
    )]
    Version,

    /// Shows detailed application information and credits
    #[command(long_about = "Displays the full application name, description, \
                            author, license, and homepage information.")]
    About,

    /// Displays detected operating system and architecture information
    #[command(long_about = "Detects and displays key system details, \
                            including the OS, CPU architecture, Linux \
                            distribution (if applicable), and available \
                            package managers.")]
    Info,

    /// Downloads a package archive or source bundle
    #[command(
        alias = "dl",
        long_about = "Downloads the binary archive (.zpa) or source bundle \
                      (.zsa) for a package to the local cache or a specified \
                      directory."
    )]
    Download(DownloadArgs),

    /// Downloads or updates the package database from the remote repository
    #[command(
        alias = "sy",
        long_about = "Syncs every configured registry into the scope's \
                      database: from its .zrepo snapshot when it publishes \
                      one, otherwise from its Git repository, then indexes \
                      the recipes that changed."
    )]
    Sync(SyncArgs),

    /// Lists installed or all available packages
    #[command(alias = "ls")]
    List(ListArgs),

    /// Shows detailed information about a package
    Show(ShowArgs),

    /// Lock a package: keep its version, hold it to a range, or forbid it
    #[command(long_about = "Locks a package for every operation that \
                            resolves packages (install, update, \
                            dependencies): `zoi pin foo` keeps the installed \
                            version, `zoi pin foo 1.2` keeps 1.2, `zoi pin \
                            'foo@<2'` or `zoi pin foo --max 1.9` allows only \
                            that range, and `zoi pin --forbid foo` never \
                            installs it. A plan that needs anything else \
                            fails and names the lock. `zoi pin list` (or \
                            `zoi pin`) shows the locks; `zoi unpin foo` \
                            removes one.")]
    Pin(PinArgs),

    /// Keep packages of the system from being removed, or list those that
    /// are protected
    #[command(long_about = "Protects packages of the system: `zoi uninstall` \
                            then refuses to remove them, also with -y, \
                            unless --remove-protected is given. They are \
                            still updated; to keep a version, use `zoi pin`. \
                            `zoi protect list` (or `zoi protect`) shows what \
                            is protected and why. Zoi, the running kernel \
                            and packages whose recipe says so are protected \
                            without this.")]
    Protect(ProtectArgs),

    /// Let protected packages be removed again, also those their recipe
    /// protects
    Unprotect {
        /// The package identifiers.
        #[arg(value_name = "INST_PACKAGES", required = true, help = PKG_SOURCE_HELP)]
        packages: Vec<String>
    },

    /// Find which package provides a specific command or file
    Provides(ProvidesArgs),

    /// Name the package that provides a missing command and offer to
    /// install it (the shells' command-not-found hooks run this)
    #[command(hide = true)]
    CommandNotFound(CommandNotFoundArgs),

    /// Fetch the split debug info of a program by its build-id, or serve
    /// it to debuggers (debuginfod)
    #[command(alias = "debuginfod")]
    Debuginfo(cmd::debuginfo::DebuginfoCommand),

    /// Visualize the dependency tree of a package
    #[command(visible_alias = "deps")]
    Tree(TreeArgs),

    /// Unpin a package, allowing it to be updated
    Unpin {
        /// The package identifier.
        #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
        package: String
    },

    /// Modify the installation reason of a package
    #[command(
        alias = "m",
        long_about = "Changes whether a package is considered explicitly installed or a dependency. Explicit packages are not removed by 'autoremove', while dependencies are if no other package requires them.",
        group(clap::ArgGroup::new("mode").required(true).args(["as_dependency", "as_explicit"]))
    )]
    Mark(MarkArgs),

    /// Updates one or more packages to their latest versions
    #[command(
        alias = "up",
        arg_required_else_help = true,
        group(
            clap::ArgGroup::new("target")
                .required(true)
                .multiple(true)
                .args(["package_names", "all", "security"])
        )
    )]
    Update(UpdateArgs),

    /// Installs one or more packages from a name, local file, URL, or git
    /// repository
    #[command(aliases = ["i", "in", "add"])]
    Install(cmd::install::args::InstallArgs),

    /// Uninstalls one or more packages previously installed by Zoi
    #[command(
        aliases = ["un", "rm", "remove"],
        long_about = "Removes one or more packages' files from the Zoi store and deletes their symlinks from the bin directory. This command will fail if a package was not installed by Zoi."
    )]
    Uninstall(cmd::uninstall::args::UninstallArgs),

    /// Execute a command defined in a local zoi.lua file
    #[command(long_about = "Execute a command from zoi.lua. If no command is \
                            specified, it will launch an interactive prompt \
                            to choose one. Everything after the task is \
                            passed to it, flags included (even -h, -y or \
                            --), each as one quoted word; Zoi's own options \
                            go before the task.")]
    Run {
        /// The task to run, followed by the arguments to pass to it (flags
        /// included, each passed as one quoted word)
        #[arg(
            value_name = "TASK [ARGS]",
            num_args = 0..,
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        task_and_args: Vec<String>
    },

    /// Manage and set up project environments from a local zoi.lua file
    #[command(long_about = "Checks for required packages and runs setup \
                            commands for a defined environment. If no \
                            environment is specified, it launches an \
                            interactive prompt.\n\n`zoi env allow` lets the \
                            shell hook activate this project and the project \
                            add its registries, with its zoi.lua as it is \
                            now; `zoi env deny` takes that back.")]
    Env(EnvArgs),

    /// Enter a development shell for the current project
    #[command(
        alias = "develop",
        long_about = "Loads the project configuration from zoi.lua, ensures \
                      all required packages are installed locally, sets up \
                      environment variables (PATH, LD_LIBRARY_PATH, etc.), \
                      and drops you into a subshell."
    )]
    Dev(DevArgs),

    /// Upgrades the Zoi binary to the latest version
    #[command(
        alias = "ug",
        long_about = "Upgrades Zoi to the latest version. By default, it \
                      attempts a delta upgrade (bsdiff) to minimize download \
                      size. If the delta upgrade is unavailable or fails, it \
                      automatically falls back to a full download."
    )]
    Upgrade(UpgradeArgs),

    /// Removes packages that were installed as dependencies but are no longer
    /// needed
    Autoremove(AutoremoveArgs),

    /// Explains why a package is installed
    Why(WhyArgs),

    /// Find which package owns a file
    #[command(alias = "owns")]
    Owner {
        /// Path to the file
        #[arg(value_hint = ValueHint::FilePath)]
        path: std::path::PathBuf
    },

    /// List all files owned by a package
    Files(FilesArgs),

    /// Inspect and choose alternative implementations
    ///
    /// For commands with several interchangeable implementations, such as awk,
    /// vi or editor. Packages register alternatives and Zoi keeps the canonical
    /// path pointing at the one with the highest priority, which can be
    /// overridden per system without reinstalling anything.
    #[command(subcommand, name = "alt")]
    Alt(AltCommand),

    /// Shows the history of package operations
    History(HistoryArgs),

    /// Searches for packages by name or description
    #[command(
        alias = "s",
        long_about = "Searches for a case-insensitive term in the name, \
                      description, and tags of all available packages in the \
                      database. Filter by repo, type, or tags."
    )]
    Search(SearchArgs),

    /// Start, stop and show services, of installed packages or the system
    #[command(alias = "svc", long_about = cmd::service::LONG_ABOUT)]
    Service(cmd::service::ServiceCommand),

    /// Set up shell completions or enter an ephemeral environment with specific
    /// packages
    #[command(
        long_about = "If a shell is provided, it installs completion scripts and adds Zoi's programs to PATH; with --remove it takes both back. If 'hook' is provided, it outputs shell-specific hook scripts for auto-activation. If packages are provided via --package/-p, it enters a temporary subshell with those packages available in PATH.",
        arg_required_else_help = true,
        group(clap::ArgGroup::new("shell_action").required(true).args(["shell", "hook", "packages"]).multiple(true))
    )]
    Shell(ShellArgs),

    /// Execute a package binary directly with its dependencies resolved
    #[command(
        alias = "x",
        long_about = "Resolves a package and its dependencies, installs them \
                      if needed, then runs the requested binary directly. \
                      Without --bin it runs the package's only binary, or the \
                      one named after the package; a package with several \
                      other binaries needs --bin. Everything after the \
                      package is passed to the binary, flags included (even \
                      -h, -v, -y, --bin, --offline or --); Zoi's own options \
                      go before the package. Uses bwrap for sandboxed \
                      packages."
    )]
    Exec(ExecArgs),

    /// Clones the git repository of a package
    Clone(CloneArgs),

    /// Manage Zoi's local cache
    Cache {
        /// The cache subcommand to execute.
        #[command(subcommand)]
        command: CacheCommands
    },

    /// Inspect recorded transactions
    #[command(alias = "tx")]
    Transaction {
        /// The transaction subcommand to execute.
        #[command(subcommand)]
        command: TransactionCommands
    },

    /// Manage and author Zoi registries
    #[command(alias = "reg")]
    Registry(cmd::registry::RegistryCommand),

    /// Show or change Zoi's settings (config.yaml)
    Config(cmd::config::ConfigCommand),

    /// Manage declarative user environments (home.lua)
    Home(cmd::home::HomeCommand),

    /// Manage the underlying `ZoiOS` system (`ZoiOS` only)
    System(cmd::system::SystemCommand),

    /// Manage package repositories
    #[command(
        aliases = ["repositories"],
        long_about = "Manages the list of package repositories used by Zoi.\n\nCommands:\n- add (alias: a): Add an official repo by name or clone from a git URL.\n- remove|rm: Remove a repo from active list (repo rm <name>).\n- list|ls: Show active repositories by default; use 'list all' to show all available repositories.\n- git: Manage cloned git repositories (git ls, git rm <repo-name>)."
    )]
    Repo(cmd::repo::RepoCommand),

    /// Manage telemetry settings (opt-in analytics)
    #[command(long_about = "Manage opt-in anonymous telemetry used to \
                            understand package popularity. Default is \
                            disabled.")]
    Telemetry {
        /// The telemetry subcommand to execute.
        #[command(subcommand)]
        command: TelemetrySubcommand
    },

    /// Create a zoi.lua project file in the current directory
    Init {
        /// Overwrite an existing zoi.lua
        #[arg(short, long)]
        force: bool
    },

    /// Create an application using a package template
    Create(CreateArgs),

    /// Downgrade a package to a specific version from local cache or store
    #[command(
        alias = "dg",
        long_about = "Install an older version of a package. Without a \
                      version, choose one from the local store or archive \
                      cache. This is useful if a recent update has introduced \
                      bugs or compatibility issues."
    )]
    Downgrade(DowngradeArgs),

    /// Manage Zoi extensions
    #[command(alias = "ext")]
    Extension(ExtensionCommand),

    /// Rollback a package to the previously installed version
    Rollback(RollbackArgs),

    /// Shows a manual page: a package's, a program's, or one by name
    Man(ManArgs),

    /// Build, create, and manage Zoi packages
    #[command(alias = "pkg")]
    Package(cmd::package::PackageCommand),

    /// Manage PGP keys for package signature verification
    Pgp(cmd::pgp::PgpCommand),

    /// Helper commands for various tasks
    Helper(cmd::helper::HelperCommand),

    /// Checks for common issues and provides actionable suggestions
    Doctor(DoctorArgs),

    /// Audit installed or all packages for security vulnerabilities
    #[command(long_about = "Checks the installed packages against the \
                            security advisories of the synced registries. \
                            Exits with 3 when it finds vulnerable packages, \
                            and with 1 when something could not be checked.")]
    Audit(AuditArgs),

    /// Execute an external subcommand.
    #[command(external_subcommand)]
    External(Vec<String>)
}

/// What `zoi env` can be given.
#[derive(clap::Args)]
struct EnvArgs {
    /// The alias of the environment to set up, or `allow` or `deny`
    env_alias: Option<String>,

    /// Export environment variables for the current shell
    #[arg(long, value_enum, hide = true)]
    export_shell: Option<Shell>
}

/// What `zoi dev` can be given.
#[derive(clap::Args)]
struct DevArgs {
    /// Command to run in the dev shell instead of an interactive shell
    #[arg(short, long)]
    run: Option<String>,
    /// Temporary clone a repository and enter its development shell
    #[arg(long)]
    repo: Option<String>
}

/// What `zoi why` can be given.
#[derive(clap::Args)]
struct WhyArgs {
    /// The package identifier.
    #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
    package_name: String,
    /// Only the copy installed in this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>
}

/// What `zoi files` can be given.
#[derive(clap::Args)]
struct FilesArgs {
    /// The package identifier.
    #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
    package: String,
    /// Only the copy installed in this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>
}

/// What `zoi clone` can be given.
#[derive(clap::Args)]
struct CloneArgs {
    /// The package identifier (e.g. @repo/name, path, or URL)
    #[arg(value_name = "ALL_PACKAGES", required = true, help = PKG_SOURCE_HELP)]
    package: String,
    /// The location to clone the repository to
    #[arg(value_name = "LOCATION")]
    location: Option<String>
}

/// What `zoi create` can be given.
#[derive(clap::Args)]
struct CreateArgs {
    /// The package source identifier.
    #[arg(value_name = "ALL_SOURCES", help = PKG_SOURCE_HELP)]
    source: String,
    /// The application name to substitute into template commands
    app_name: Option<String>
}

/// What `zoi rollback` can be given.
#[derive(clap::Args)]
struct RollbackArgs {
    /// The package identifier.
    #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
    package: String,
    /// Only the copy installed in this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>
}

/// What `zoi complete` can be given.
#[derive(clap::Args)]
struct CompleteArgs {
    /// The shell to complete for
    #[arg(value_enum)]
    shell: Shell,
    /// Current word index (1-based)
    index: usize,
    /// All words in the command line
    words: Vec<String>
}

/// What `zoi download` can be given.
#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct DownloadArgs {
    /// Package identifiers (e.g. @repo/name, path, or URL)
    #[arg(
        value_name = "PACKAGE",
        required_unless_present = "distro",
        help = PKG_SOURCE_HELP
    )]
    packages: Vec<String>,

    /// Download the binary archive (.zpa) [default]
    #[arg(long, group = "type")]
    archive: bool,

    /// Download the source bundle (.zsa)
    #[arg(long, group = "type", conflicts_with = "deps")]
    source: bool,

    /// Directory to output the downloaded files to (with --db: the
    /// set's archives/ directory)
    #[arg(short, long)]
    output_dir: Option<PathBuf>,

    /// Download every package the installation needs: the whole
    /// dependency closure, resolved as `zoi install` would, with the
    /// archives' signatures
    #[arg(long)]
    deps: bool,

    /// Download nothing: only check that every archive could be, and
    /// fail with those that are not published
    #[arg(long, requires = "deps", conflicts_with = "output_dir")]
    check: bool,

    /// Resolve for a fresh system of this distribution (parlex, zoios)
    /// instead of this machine: this machine's libraries and installed
    /// packages satisfy nothing
    #[arg(long = "for", value_name = "DISTRO", requires = "deps")]
    for_distro: Option<String>,

    /// Also download what an installation of this distribution may need
    /// (base, kernels, the profile, every installer choice, firmware):
    /// a distribution definition file, or the id of the installed one
    /// (parlex, from @core/parlex/installer). Implies --for
    #[arg(long, value_name = "DISTRO|FILE", requires = "deps")]
    distro: Option<String>,

    /// The profile of --distro (default: its default one); repeatable
    #[arg(long = "profile", value_name = "NAME", requires = "distro")]
    profiles: Vec<String>,

    /// The platform to download for (only this machine's, e.g.
    /// linux-amd64)
    #[arg(long, value_name = "PLATFORM", requires = "deps")]
    platform: Option<String>,

    /// The scope to resolve for (system with --for)
    #[arg(long, value_enum, requires = "deps")]
    scope: Option<SetupScope>,

    /// Resolve with the offline package set at DIR (zoi sync --output),
    /// downloading into its archives/ directory
    #[arg(
        long,
        value_name = "DIR",
        requires = "deps",
        value_hint = ValueHint::DirPath
    )]
    db: Option<PathBuf>
}

/// What `zoi sync` can be given.
#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct SyncArgs {
    /// The sync subcommand to execute.
    #[command(subcommand)]
    command: Option<SyncCommands>,

    /// Show the full git output
    #[arg(short, long)]
    verbose: bool,

    /// Fallback to other mirrors if the default one fails
    #[arg(long)]
    fallback: bool,

    /// Do not check for installed package managers (not applicable to
    /// --local, which never checks them)
    #[arg(long = "no-pm", conflicts_with = "local")]
    no_package_managers: bool,

    /// Fetch and index every registry again, and accept one that went
    /// back to an older state, which a sync refuses otherwise. What is on
    /// disk stays until the new copy is complete
    #[arg(long)]
    force: bool,

    /// Clone registries with their full Git history, and deepen existing
    /// shallow clones, instead of fetching only the latest commit.
    /// `--pure` builds use the history to fall back to a package's last
    /// published version.
    #[arg(long, conflicts_with = "local")]
    full_history: bool,

    /// Sync registries to the project's local .zoi/pkgs/db/ using
    /// revisions from zoi.lua
    #[arg(long)]
    local: bool,

    /// When used with --local, sync using revisions from zoi.lock instead
    /// of zoi.lua
    #[arg(long, requires = "local")]
    frozen: bool,

    /// The scope to sync the registries to
    #[arg(long, value_enum, conflicts_with = "local")]
    scope: Option<SetupScope>,

    /// Do not list the installed packages that have updates afterwards
    #[arg(long, conflicts_with = "local")]
    no_outdated: bool,

    /// Write how many updates there are to FILE, for the login message
    /// (or remove it when there are none), instead of listing them:
    /// what zoi-update-notice.timer runs
    #[arg(
        long,
        value_name = "FILE",
        value_hint = ValueHint::FilePath,
        conflicts_with_all = ["local", "output"]
    )]
    notice: Option<PathBuf>,

    /// Write the synced registries (database, snapshots and their
    /// signatures, keys) into DIR, an offline package set, instead of
    /// this machine's database, which is left untouched
    #[arg(
        long,
        value_name = "DIR",
        value_hint = ValueHint::DirPath,
        conflicts_with_all = ["local", "scope", "force", "frozen"]
    )]
    output: Option<PathBuf>
}

/// What `zoi list` can be given.
#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct ListArgs {
    /// List all packages from the database, not just installed ones
    #[arg(short, long)]
    all: bool,
    /// List only installed packages that have updates available
    #[arg(short, long)]
    outdated: bool,
    /// Filter by registry handle (e.g. 'zoidberg')
    #[arg(long)]
    registry: Option<String>,
    /// Filter by repository (e.g. 'main', 'extra')
    #[arg(long)]
    repo: Option<String>,
    /// Filter by package type (package, app, collection, extension)
    #[arg(short = 't', long = "type")]
    package_type: Option<String>,
    /// List packages not found in any configured registry
    #[arg(short = 'm', long)]
    foreign: bool,
    /// List installed packages whose archive this key signed: the name of a
    /// key in the keyring, or a full fingerprint
    #[arg(long, value_name = "KEY", conflicts_with_all = ["all", "outdated"])]
    signed_by: Option<String>,
    /// List only package names (internal use for completions)
    #[arg(long, hide = true)]
    names: bool,
    /// List packages with descriptions for completion
    #[arg(long, hide = true)]
    completion: bool,
    /// With --all, list each sub-package of a split package (shown as
    /// `name:sub`) instead of one row per package
    #[arg(short = 's', long)]
    sub_packages: bool,

    /// Print the result as JSON
    #[arg(long)]
    json: bool
}

/// What `zoi show` can be given.
#[derive(clap::Args)]
struct ShowArgs {
    /// The package identifier.
    #[arg(value_name = "ALL_PACKAGES", help = PKG_SOURCE_HELP)]
    package_name: String,
    /// Display the raw, unformatted package file
    #[arg(long)]
    raw: bool,
    /// Use PURL (Package URL) specification for resolving package
    #[arg(long)]
    purl: bool,
    /// List the versions its registry has: the newest and the older ones
    /// it still keeps
    #[arg(long, conflicts_with = "raw")]
    versions: bool,
    /// Show the installed copy of this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>,

    /// Print the result as JSON
    #[arg(long, conflicts_with_all = ["raw", "purl", "versions"])]
    json: bool
}

/// What `zoi pin` can be given.
#[derive(clap::Args)]
struct PinArgs {
    /// The package (`foo`, `foo@<2`), or `list` to show the locks.
    #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
    package: Option<String>,
    /// The version to keep (default: the installed one)
    version: Option<String>,
    /// Allow no version past this one
    #[arg(long, value_name = "VERSION", conflicts_with_all = ["version", "forbid"])]
    max: Option<String>,
    /// Never install the package
    #[arg(long, conflicts_with_all = ["version", "max"])]
    forbid: bool,
    /// Keep the version installed in this scope, when both have one
    #[arg(long, value_enum, conflicts_with_all = ["version", "max", "forbid"])]
    scope: Option<InstallScope>
}

/// What `zoi protect` can be given.
#[derive(clap::Args)]
struct ProtectArgs {
    /// The packages, or `list` to show what is protected.
    #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
    packages: Vec<String>,
    /// Print what is protected as JSON
    #[arg(long)]
    json: bool
}

/// What `zoi provides` can be given.
#[derive(clap::Args)]
struct ProvidesArgs {
    /// The command or file path to search for
    term: String,
    /// Also search the registries' full file lists (fetched once, then
    /// cached), even when the synced packages answer
    #[arg(long)]
    refresh: bool,
    /// Print the packages as JSON
    #[arg(long)]
    json: bool
}

/// What `zoi command-not-found` can be given.
#[derive(clap::Args)]
struct CommandNotFoundArgs {
    /// The shell asking (bash, zsh, fish, powershell or elvish), for its
    /// message
    #[arg(long, default_value = "sh")]
    shell: String,
    /// Install without running the command afterwards
    #[arg(long)]
    no_run: bool,
    /// The command that was not found
    command: String,
    /// Its arguments, to run it with once installed
    #[arg(num_args = 0.., trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>
}

/// What `zoi tree` can be given.
#[derive(clap::Args)]
struct TreeArgs {
    /// The package identifier(s).
    #[arg(value_name = "ALL_PACKAGES", required = true, help = PKG_SOURCE_HELP)]
    packages: Vec<String>,
    /// Show the packages in the synced registries that depend on these
    /// packages, and what depends on those, instead of their
    /// dependencies
    #[arg(short, long, visible_alias = "invert")]
    reverse: bool,
    /// Also list every declared dependency of the packages: build
    /// dependencies of each build type, test dependencies, optional,
    /// recommended and per-sub-package ones, and those detected from
    /// the build (includes --optional)
    #[arg(short, long, conflicts_with = "reverse")]
    all: bool,
    /// Also resolve optional dependencies into the tree, and list each
    /// package's option groups (every choice), optional and
    /// recommended dependencies and the packages it supplements
    #[arg(short, long, conflicts_with = "reverse")]
    optional: bool
}

/// What `zoi mark` can be given.
#[derive(clap::Args)]
struct MarkArgs {
    /// The package identifier(s).
    #[arg(value_name = "INST_PACKAGES", required = true, help = PKG_SOURCE_HELP)]
    packages: Vec<String>,

    /// Mark packages as dependencies
    #[arg(long, aliases = ["asdeps"])]
    as_dependency: bool,

    /// Mark packages as explicitly installed
    #[arg(long, aliases = ["asexpl"], conflicts_with = "as_dependency")]
    as_explicit: bool,

    /// Only packages installed in this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>
}

/// What `zoi update` can be given.
#[derive(clap::Args)]
#[command(group(
    clap::ArgGroup::new("everything")
        .args(["all", "security"])
        .multiple(true)
))]
#[allow(clippy::struct_excessive_bools)]
struct UpdateArgs {
    /// The package names to update.
    #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
    package_names: Vec<String>,

    /// Update all installed packages
    #[arg(long, conflicts_with = "package_names")]
    all: bool,

    /// Only update what fixes a known security problem, with what that
    /// needs, among all installed packages
    #[arg(long, conflicts_with = "package_names")]
    security: bool,

    /// Do not actually perform the update, just show what would be done
    #[arg(long)]
    dry_run: bool,
    /// Explain why each selected update is included or skipped
    #[arg(long)]
    explain: bool,
    /// Emit machine-readable update plan JSON
    #[arg(long, requires = "dry_run")]
    plan_json: bool,
    /// Show additional update details
    #[arg(long, short)]
    verbose: bool,
    /// Interactively choose which upgradable packages to update (with
    /// --all)
    #[arg(long, requires = "everything")]
    interactive: bool,
    /// Only update packages installed in this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>,
    /// Only download and verify the updates' archives into the archive
    /// cache, installing nothing (for `zoi --offline update --all` later,
    /// as offline updates do)
    #[arg(long, requires = "everything", conflicts_with = "dry_run")]
    download_only: bool,
    /// Also update when installed packages need something the new
    /// versions no longer have, without asking (--yes does not)
    #[arg(long)]
    allow_broken: bool,
    /// Keep the dependencies nothing needs any more after the update
    /// (`zoi autoremove` removes them later)
    #[arg(long, alias = "noautoremove")]
    keep_deps: bool
}

/// What `zoi upgrade` can be given.
#[derive(clap::Args)]
struct UpgradeArgs {
    /// Only say whether there is a newer version, and how to get it
    #[arg(long, conflicts_with_all = ["force", "tag", "branch"])]
    check: bool,

    /// With --check, print the result as JSON
    #[arg(long, requires = "check")]
    json: bool,

    /// Upgrade even when already on the latest version or when a package
    /// manager installed Zoi, and download the full binary instead of a
    /// delta
    #[arg(long)]
    force: bool,

    /// Upgrade to a specific git tag
    #[arg(long)]
    tag: Option<String>,

    /// Upgrade to the latest release of a specific branch (e.g. Prod, Pub)
    #[arg(long)]
    branch: Option<String>
}

/// What `zoi autoremove` can be given.
#[derive(clap::Args)]
struct AutoremoveArgs {
    /// Do not actually remove packages, just show what would be done
    #[arg(long)]
    dry_run: bool,

    /// Only remove packages installed in this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>,

    /// Print what would be removed as JSON
    #[arg(long, requires = "dry_run")]
    json: bool,

    /// Print what is done to each package, also on a terminal
    #[arg(long)]
    verbose: bool
}

/// What `zoi history` can be given.
#[derive(clap::Args)]
struct HistoryArgs {
    /// Verify audit log chain integrity instead of printing history
    /// entries
    #[arg(long, conflicts_with = "export")]
    verify: bool,
    /// Export audit history to a file (default format: JSON array with
    /// chain fields)
    #[arg(long, value_hint = ValueHint::FilePath, conflicts_with = "verify")]
    export: Option<std::path::PathBuf>,
    /// Export in newline-delimited JSON (ndjson) instead of a JSON array
    #[arg(long, requires = "export")]
    ndjson: bool,
    /// Print the history as JSON
    #[arg(long, conflicts_with_all = ["verify", "export"])]
    json: bool
}

/// What `zoi search` can be given.
#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct SearchArgs {
    /// The term to search for (e.g. 'editor', 'cli')
    search_term: String,
    /// Filter by registry handle (e.g. 'zoidberg')
    #[arg(long)]
    registry: Option<String>,
    /// Filter by repository (e.g. 'main', 'extra')
    #[arg(long)]
    repo: Option<String>,
    /// Filter by package type (package, app, collection, extension)
    #[arg(long = "type")]
    package_type: Option<String>,
    /// Filter by tags (any match). Multiple via comma or repeated -t
    #[arg(short = 't', long = "tag", value_delimiter = ',', num_args = 1)]
    tags: Option<Vec<String>>,
    /// Sort results by field (name, repo, type, version)
    #[arg(long, default_value = "name")]
    sort: String,
    /// Search for files provided by packages instead of package names
    #[arg(short, long)]
    files: bool,
    /// With --files, also search the registries' full file lists
    /// (fetched once, then cached), even when the local database answers
    #[arg(long, requires = "files")]
    refresh: bool,
    /// Open results in an interactive TUI
    #[arg(short = 'i', long)]
    interactive: bool,
    /// List each sub-package of a split package (shown as `name:sub`)
    /// instead of one result per package
    #[arg(short = 's', long)]
    sub_packages: bool,

    /// Print the result as JSON
    #[arg(long, conflicts_with = "interactive")]
    json: bool
}

/// What `zoi shell` can be given.
#[derive(clap::Args)]
struct ShellArgs {
    /// The shell to set up completions for
    #[arg(value_enum)]
    shell: Option<Shell>,
    /// Generate a shell hook for automatic environment activation
    #[arg(long)]
    hook: bool,
    /// Remove what setting up the shell added: the completions and Zoi's
    /// directory on PATH
    #[arg(
        long,
        requires = "shell",
        conflicts_with_all = ["hook", "packages", "run"]
    )]
    remove: bool,
    /// The scope to apply the setup to (user or system-wide)
    #[arg(long, value_enum, default_value = "user")]
    scope: SetupScope,
    /// Packages to include in the ephemeral environment
    #[arg(short, long = "package", value_name = "ALL_PACKAGES")]
    packages: Vec<String>,
    /// Command to run in the ephemeral environment instead of an
    /// interactive shell
    #[arg(short, long)]
    run: Option<String>,
    /// Show additional details (resolution, installation progress, etc.)
    #[arg(long, short)]
    verbose: bool
}

/// What `zoi exec` can be given.
#[derive(clap::Args)]
struct ExecArgs {
    /// Specific binary to run (required if package provides multiple
    /// binaries)
    #[arg(long)]
    bin: Option<String>,

    /// Show additional execution details
    #[arg(long, short)]
    verbose: bool,

    /// The package to run, followed by the arguments to pass to its
    /// binary (flags included)
    #[arg(
        value_name = "PACKAGE [ARGS]",
        required = true,
        num_args = 1..,
        trailing_var_arg = true,
        allow_hyphen_values = true
    )]
    package_and_args: Vec<String>
}

/// What `zoi downgrade` can be given.
#[derive(clap::Args)]
struct DowngradeArgs {
    /// The package identifier.
    #[arg(value_name = "INST_PACKAGES", help = PKG_SOURCE_HELP)]
    package: String,

    /// The older version to install (1.2.0, or 1.2.0-2 for that build);
    /// asked for when left out
    #[arg(value_name = "VERSION")]
    version: Option<String>,

    /// Only the copy installed in this scope
    #[arg(long, value_enum)]
    scope: Option<InstallScope>
}

/// What `zoi man` can be given.
#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct ManArgs {
    /// A package, or a page (`zoi.1`; without the section, the only page
    /// so named)
    #[arg(value_name = "ALL_PACKAGES")]
    package_name: String,
    /// Show the registry's page even when the package is installed
    #[arg(long)]
    upstream: bool,
    /// Print the page instead of opening a viewer
    #[arg(long)]
    raw: bool,
    /// Print the page laid out as plain text, 80 columns wide
    #[arg(long, conflicts_with_all = ["raw", "list"])]
    text: bool,
    /// Show a specific manual page (e.g. 'zbsdiff.1' or 'zbsdiff.3').
    /// Defaults to the page matching the package name in section 1.
    #[arg(long)]
    page: Option<String>,
    /// List the package's manual pages instead of showing one
    #[arg(short, long, conflicts_with = "page")]
    list: bool
}

/// What `zoi doctor` can be given.
#[derive(clap::Args)]
struct DoctorArgs {
    /// Rebuild the database of installed packages and their files from
    /// the package store, instead of running the checks
    #[arg(long)]
    rebuild_db: bool,
    /// Print what the checks find as JSON
    #[arg(long, conflicts_with = "rebuild_db")]
    json: bool,
    /// Do something about a finding, instead of running the checks
    #[arg(long, value_enum, value_name = "FIX", conflicts_with_all = ["rebuild_db", "json"])]
    fix: Option<DoctorFix>
}

/// What `zoi audit` can be given.
#[derive(clap::Args)]
struct AuditArgs {
    /// Show all vulnerabilities from the database, not just for installed
    /// packages
    #[arg(short, long)]
    all: bool,
    /// Filter by registry handle
    #[arg(long)]
    registry: Option<String>,
    /// Filter by repository
    #[arg(long)]
    repo: Option<String>,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
    /// Audit what a fresh system of this distribution (parlex, zoios)
    /// would get with these packages, instead of what is installed
    #[arg(
        long = "for",
        value_name = "DISTRO",
        requires = "packages",
        conflicts_with_all = ["all", "registry", "repo"]
    )]
    for_distro: Option<String>,
    /// The packages to audit with --for
    #[arg(value_name = "PACKAGE", requires = "for_distro")]
    packages: Vec<String>
}

/// The extension management command.
#[derive(clap::Parser, Debug)]
pub struct ExtensionCommand {
    /// The extension subcommand to execute.
    #[command(subcommand)]
    pub command: ExtensionCommands
}

/// The available extension subcommands.
#[derive(clap::Subcommand, Debug)]
pub enum ExtensionCommands {
    /// Add an extension
    Add {
        /// The name of the extension to add
        #[arg(required = true)]
        name: String,
        /// Only show what it changes
        #[arg(long)]
        dry_run: bool,
        /// Show that as JSON
        #[arg(long, requires = "dry_run")]
        json: bool
    },
    /// Remove an extension
    Remove {
        /// The name of the extension to remove
        #[arg(required = true)]
        name: String
    },
    /// List the extensions that were added, and the plugins there are
    #[command(alias = "ls")]
    List {
        /// List them as JSON
        #[arg(long)]
        json: bool
    },
    /// Have Zoi run a plugin from now on, as its file is now
    Trust {
        /// The name of the plugin
        #[arg(required = true)]
        name: String
    }
}

/// Whether `command` only looks at plugins and extensions, or decides which
/// plugins are trusted: no plugin runs then, and none is asked about.
fn is_about_plugins(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Extension(ExtensionCommand {
            command: ExtensionCommands::List { .. }
                | ExtensionCommands::Trust { .. }
                | ExtensionCommands::Add { dry_run: true, .. }
        })
    )
}

/// The available sync subcommands.
#[derive(clap::Subcommand, Clone)]
pub enum SyncCommands {
    /// Add a new registry
    Add {
        /// URL of the registry to add
        url: String
    },
    /// Remove a configured registry by its handle
    Remove {
        /// Handle of the registry to remove
        handle: String
    },
    /// List configured registries
    #[command(alias = "ls")]
    List,
    /// Set the default registry URL
    Set {
        /// URL, handle of a built-in registry, or `default`
        url: String
    }
}

/// The available cache management subcommands.
#[derive(clap::Subcommand)]
pub enum CacheCommands {
    /// Add package archive(s) to the local cache
    Add {
        /// Path to the .zpa archive(s)
        #[arg(required = true)]
        files: Vec<std::path::PathBuf>
    },
    /// Clear the entire Zoi cache
    #[command(alias = "clean")]
    Clear {
        /// Do not actually clear the cache, just show what would be done
        #[arg(long)]
        dry_run: bool,
        /// Remove leftover directories of interrupted installs and old
        /// versions from the package store instead of clearing the cache
        #[arg(long)]
        store: bool,
        /// Print what would be removed from the store as JSON
        #[arg(long, requires_all = ["dry_run", "store"])]
        json: bool
    },
    /// List all archives currently in the cache
    #[command(alias = "ls")]
    List,
    /// Manage cache mirrors used for archive downloads
    Mirror {
        /// The cache mirror subcommand to execute.
        #[command(subcommand)]
        command: CacheMirrorCommands
    }
}

/// The available cache mirror management subcommands.
#[derive(clap::Subcommand)]
pub enum CacheMirrorCommands {
    /// Add a cache mirror base URL
    Add {
        /// Mirror base URL
        url: String
    },
    /// Remove a cache mirror base URL
    Remove {
        /// Mirror base URL
        url: String
    },
    /// List configured cache mirrors
    #[command(alias = "ls")]
    List
}

/// The available transaction management subcommands.
#[derive(clap::Subcommand)]
pub enum TransactionCommands {
    /// List known transaction logs
    #[command(alias = "ls")]
    List {
        /// Print the list as JSON
        #[arg(long)]
        json: bool
    },
    /// Show details for a transaction
    Show {
        /// Transaction ID
        id: String
    },
    /// List modified files for a transaction
    Files {
        /// Transaction ID
        id: String
    },
    /// Keep the changes of a transaction that was interrupted, so it is no
    /// longer reported as unfinished
    Commit {
        /// Transaction ID
        id: String
    },
    /// Undo a transaction by reverting all of its recorded operations.
    /// Defaults to the most recent transaction when no ID is given.
    #[command(alias = "rollback")]
    Undo {
        /// Transaction ID (defaults to the last transaction)
        id: Option<String>,
        /// Do not actually undo it, just show what would be done
        #[arg(long)]
        dry_run: bool,
        /// Also remove packages the system may not work without, if the
        /// transaction installed them
        #[arg(long)]
        remove_protected: bool
    }
}

/// The available actions for telemetry.
#[derive(clap::Subcommand, Clone)]
pub enum TelemetrySubcommand {
    /// Show the current telemetry status.
    Status,
    /// Enable anonymous telemetry.
    Enable,
    /// Disable anonymous telemetry.
    Disable,
    /// Print the events that wait to be sent, exactly as they are sent.
    Show,
    /// Manage local crash reports (`.zoicrash` files in
    /// `$XDG_STATE_HOME/zoi/crash`).
    Crash {
        /// The crash-report action to perform.
        #[command(subcommand)]
        command: CrashSubcommand
    },
    /// Deliver queued analytics events (internal: spawned detached after
    /// commands that enqueue telemetry, never runs on the hot path).
    #[command(hide = true)]
    Flush
}

/// The available crash-report actions.
#[derive(clap::Subcommand, Clone)]
pub enum CrashSubcommand {
    /// List locally stored crash reports.
    #[command(alias = "ls")]
    List,
    /// Print a crash report envelope to stdout.
    Show {
        /// Crash report file name or full path.
        file: PathBuf
    },
    /// Upload a crash report to Sentry (requires telemetry opt-in).
    Send {
        /// Crash report file name or full path.
        file: PathBuf
    },
    /// Delete all locally stored crash reports.
    Clear
}

/// The tool to run when Zoi was started as `program` (argv[0]) through one of
/// its shims, a link named after the tool. `None` when it was started as
/// itself: by its own name `own_name`, as a downloaded release
/// (`zoi-linux-amd64`), or by whatever name its file `exe` (with links
/// resolved, where shims are always links) has.
fn shim_name_for(
    program: &std::path::Path,
    own_name: &str,
    exe: Option<&std::path::Path>
) -> Option<String> {
    let name = program.file_name()?.to_string_lossy().into_owned();
    // The own name in any case and with `.exe`, as Windows starts it.
    let lower = name.to_lowercase();
    let is_own = name == own_name
        || (cfg!(windows)
            && lower.strip_suffix(".exe").unwrap_or(&lower) == own_name);
    let is_release = lower
        .strip_prefix(own_name)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|rest| {
            ["linux-", "macos-", "windows-"]
                .iter()
                .any(|os| rest.starts_with(os))
        });
    let is_file = exe
        .and_then(std::path::Path::file_name)
        .is_some_and(|file| file.to_string_lossy() == name);
    (!is_own && !is_release && !is_file).then_some(name)
}

/// The tool this process has to run, when it was started through a shim
/// (see [`shim_name_for`]); `program` is argv[0] and `own_name` the name of
/// this program.
#[must_use]
pub fn shim_name(
    program: Option<&std::ffi::OsString>,
    own_name: &str
) -> Option<String> {
    // On Windows a shim can be a copy, so the file's name says nothing.
    let exe = if cfg!(unix) {
        std::env::current_exe().and_then(std::fs::canonicalize).ok()
    } else {
        None
    };
    shim_name_for(std::path::Path::new(program?), own_name, exe.as_deref())
}

/// Returns the analytics name for a subcommand.
fn command_name(command: &Commands) -> &'static str {
    match command {
        Commands::GenerateCompletions { .. } => "generate-completions",
        Commands::Complete(_) => "complete",
        Commands::Version => "version",
        Commands::About => "about",
        Commands::Info => "info",
        Commands::Download(_) => "download",
        Commands::Sync(_) => "sync",
        Commands::List(_) => "list",
        Commands::Show(_) => "show",
        Commands::Pin(_) => "pin",
        Commands::Protect(_) => "protect",
        Commands::Unprotect { .. } => "unprotect",
        Commands::Provides(_) => "provides",
        Commands::CommandNotFound(_) => "command-not-found",
        Commands::Debuginfo(_) => "debuginfo",
        Commands::Tree(_) => "tree",
        Commands::Unpin { .. } => "unpin",
        Commands::Mark(_) => "mark",
        Commands::Update(_) => "update",
        Commands::Install(_) => "install",
        Commands::Uninstall(_) => "uninstall",
        Commands::Run { .. } => "run",
        Commands::Env(_) => "env",
        Commands::Dev(_) => "dev",
        Commands::Upgrade(_) => "upgrade",
        Commands::Autoremove(_) => "autoremove",
        Commands::Why(_) => "why",
        Commands::Owner { .. } => "owner",
        Commands::Files(_) => "files",
        Commands::Alt(_) => "alt",
        Commands::History(_) => "history",
        Commands::Search(_) => "search",
        Commands::Service(_) => "service",
        Commands::Shell(_) => "shell",
        Commands::Exec(_) => "exec",
        Commands::Clone(_) => "clone",
        Commands::Cache { .. } => "cache",
        Commands::Transaction { .. } => "transaction",
        Commands::Repo(_) => "repo",
        Commands::Registry(_) => "registry",
        Commands::Config(_) => "config",
        Commands::Home(_) => "home",
        Commands::System { .. } => "system",
        Commands::Telemetry { .. } => "telemetry",
        Commands::Create(_) => "create",
        Commands::Init { .. } => "init",
        Commands::Downgrade(_) => "downgrade",
        Commands::Extension(_) => "extension",
        Commands::Rollback(_) => "rollback",
        Commands::Man(_) => "man",
        Commands::Package(_) => "package",
        Commands::Pgp(_) => "pgp",
        Commands::Helper(_) => "helper",
        Commands::Doctor(_) => "doctor",
        Commands::Audit(_) => "audit",
        Commands::External(_) => "external"
    }
}

/// Whether the shell runs `command` by itself (at each prompt, on Tab, for a
/// missing command), so that nothing else may prompt or print.
fn runs_in_a_hook(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Env(EnvArgs {
            export_shell: Some(_),
            ..
        }) | Commands::Shell(ShellArgs { hook: true, .. })
            | Commands::CommandNotFound(_)
            | Commands::Complete(_)
    )
}

/// Whether `command` starts a program or shell of the user's, which gets the
/// umask the user has.
fn starts_programs(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Run { .. }
            | Commands::Exec(_)
            | Commands::Shell(_)
            | Commands::Dev(_)
            | Commands::Env(_)
            | Commands::External(_)
    )
}

/// Runs `command` if it is one of those [`runs_in_a_hook`] knows, and returns
/// `None` for the others.
///
/// These run at every prompt, so [`run`] prepares only what they use before:
/// the sysroot, the configuration with the system's policy, offline mode and
/// the package directories. They check no signature, which the builtin keys
/// are for, use no store directory by its version, and load no plugins.
/// Installing a missing command starts another Zoi, which prepares it all.
fn run_hook_command(command: &Commands) -> Option<anyhow::Result<()>> {
    Some(match command {
        Commands::Env(EnvArgs {
            env_alias,
            export_shell: shell @ Some(_)
        }) => cmd::env::run(env_alias.as_deref(), *shell),
        Commands::Shell(ShellArgs {
            shell: named,
            hook: true,
            ..
        }) => cmd::shell::print_hook(
            named
                .or_else(crate::pkg::utils::get_current_shell)
                .unwrap_or(Shell::Bash)
        ),
        Commands::CommandNotFound(CommandNotFoundArgs {
            shell,
            no_run,
            command,
            args
        }) => cmd::command_not_found::run(shell, command, args, *no_run),
        Commands::Complete(CompleteArgs {
            shell,
            index,
            words
        }) => cmd::complete::run(*shell, *index, words),
        _ => return None
    })
}

/// Reports the `error` that `command_name` failed with, and exits.
fn fail(command_name: &str, error: &anyhow::Error) -> ! {
    zoi_telemetry::sentry_capture_error(command_name, error.as_ref());
    cmd::messages::tell();
    // With its causes: the outermost message alone can be as little as which
    // source failed.
    eprintln!("Error: {error:#}");
    zoi_core::progress::end(Some(error));
    // A task or environment step that failed: Zoi exits with its code, as
    // `zoi exec` does with the program's.
    let code = error
        .downcast_ref::<zoi_project::executor::CommandFailed>()
        .map_or(1, zoi_project::executor::CommandFailed::exit_code);
    // Flush queued Sentry events (e.g. the failure report above) before
    // exiting: `process::exit` skips destructors, so without this the
    // telemetry guard would never drain the transport queue. Bounded to ~2s
    // inside `shutdown_sentry`, then the process exits regardless of
    // delivery.
    zoi_telemetry::shutdown_sentry();
    std::process::exit(code);
}

/// Whether `command` may use the registries of the approved project in the
/// current directory. Not those that sync or change the user's or the
/// system's own registries.
fn uses_project_registries(command: &Commands) -> bool {
    !runs_in_a_hook(command)
        && !matches!(
            command,
            Commands::Sync(_)
                | Commands::Registry(_)
                | Commands::Config(_)
                | Commands::System(_)
                | Commands::Helper(_)
                | Commands::Env(_)
                | Commands::Telemetry { .. }
        )
}

/// Whether a parse error comes from running `zoi` with no arguments at all.
///
/// Clap reports that as a missing subcommand (`arg_required_else_help`) and
/// exits with status 2, the code for a usage error. `zoi` on its own is a
/// request for the overview, so it is treated like `zoi --help`. Missing
/// subcommands elsewhere (`zoi --root /mnt`, `zoi system`) stay errors.
#[must_use]
pub fn is_bare_invocation(err: &clap::Error, arg_count: usize) -> bool {
    err.kind()
        == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        && arg_count <= 1
}

/// The main entry point for the Zoi CLI.
///
/// # Errors
///
/// Returns an error if argument parsing fails, plugin loading fails, or if any
/// subcommand fails.
pub fn run() -> anyhow::Result<()> {
    let result = run_command_line();
    cmd::messages::tell();
    zoi_core::progress::end(result.as_ref().err());
    result
}

/// Does the work of [`run`].
///
/// # Errors
///
/// Returns an error in the cases named there.
fn run_command_line() -> anyhow::Result<()> {
    crate::pkg::install::build_deps::set_steps(
        cmd::post_transaction::after_build_dependencies
    );
    let styles = styling::Styles::styled()
        .header(
            styling::AnsiColor::Yellow.on_default() | styling::Effects::BOLD
        )
        .usage(styling::AnsiColor::Green.on_default() | styling::Effects::BOLD)
        .literal(styling::AnsiColor::Green.on_default())
        .placeholder(styling::AnsiColor::Cyan.on_default());

    let commit: &str = option_env!("ZOI_COMMIT_HASH").unwrap_or("dev");
    let cmd = Cli::command().styles(styles.clone());
    let matches = match cmd.clone().try_get_matches() {
        Ok(matches) => matches,
        Err(err) if is_bare_invocation(&err, std::env::args_os().len()) => {
            // Plain `zoi` asks for the overview, like `zoi --help`: print it
            // to stdout and succeed instead of clap's usage-error exit 2.
            cmd.clone().print_help()?;
            println!();
            return Ok(());
        }
        Err(err) => err.exit()
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => {
            err.print()?;
            return Err(anyhow::anyhow!("Failed to parse arguments"));
        }
    };

    #[cfg(unix)]
    if let Some(fd) = cli.progress_fd {
        zoi_core::progress::start(fd)?;
    }

    if let Some(root) = cli.root {
        crate::pkg::sysroot::set_sysroot(root);
    }

    // What the shell hook runs at every prompt: its stdout is evaluated by
    // the shell, so nothing may prompt or print there (plugins included).
    // The command-not-found handler too: it answers a mistyped command, so
    // it prints only its own message. And completion: it runs when Tab is
    // pressed, with its messages hidden, so a prompt would look like a hang.
    let is_hook_command = cli.command.as_ref().is_some_and(runs_in_a_hook);
    if is_hook_command {
        crate::pkg::config::silence_warnings();
    }

    // The helper runs as root for a command that already chose the packages,
    // and a local sync makes the project's database anew.
    if matches!(
        cli.command,
        Some(
            Commands::Helper(_) | Commands::Sync(SyncArgs { local: true, .. })
        )
    ) {
        zoi_core::project_trust::ignore_projects();
    }

    // Without its configuration Zoi would run without the system's policy,
    // so it stops. Not for `zoi config`, which helps to repair the file, nor
    // where the shell only expects an answer.
    let config = match crate::pkg::config::read_config() {
        Ok(config) => config,
        Err(_) if is_hook_command => crate::pkg::types::Config::default(),
        Err(e) if matches!(cli.command, Some(Commands::Config(_))) => {
            eprintln!("{}: {e:#}", "Warning".yellow());
            crate::pkg::types::Config::default()
        }
        Err(e) => return Err(e)
    };

    let is_offline = cli.offline || config.offline_mode;
    crate::pkg::offline::set_offline(is_offline);
    crate::pkg::install::pubgrub::set_solver_options(
        crate::pkg::install::pubgrub::SolverOptions {
            no_recommends: cli.no_recommends,
            choose: cli.choose.clone(),
            with: cli.with.clone(),
            presume: false
        }
    );

    // - Always installs the local panic hook so crashes land in
    //   `$XDG_STATE_HOME/zoi/crash/*.zoicrash`.
    // - Initializes Sentry only when opted-in with a DSN.
    // - Prompts to upload pending crashes on interactive TTYs when opted-in,
    //   except for telemetry-management commands: opting out (or inspecting
    //   crashes) must never be gated behind an upload prompt for potentially
    //   sensitive reports.
    let prompt_pending_crashes =
        !cli.yes && !matches!(cli.command, Some(Commands::Telemetry { .. }));
    // What nobody typed, the queue flusher included, is no session: sending
    // one would hold up every prompt.
    let _telemetry_guards = if is_hook_command
        || matches!(
            cli.command,
            Some(Commands::Telemetry {
                command: TelemetrySubcommand::Flush
            })
        ) {
        zoi_telemetry::init_crash_reports()
    } else {
        zoi_telemetry::init_telemetry(prompt_pending_crashes)
    };

    zoi_core::overwrite::set_patterns(&cli.overwrite)?;
    zoi_core::advisories::set_accepted(&cli.accept_advisory);

    let mut all_pkg_dirs = cli.pkg_dirs;
    for dir in config.pkg_dirs {
        let path = std::path::PathBuf::from(dir);
        if !all_pkg_dirs.contains(&path) {
            all_pkg_dirs.push(path);
        }
    }
    crate::pkg::pkgdir::set_pkg_dirs(all_pkg_dirs);

    if cli.version_flag {
        cmd::version::run(BRANCH, STATUS, NUMBER, commit);
        return Ok(());
    }

    if (!is_hook_command || cli.archives.is_some())
        && let Err(e) = crate::pkg::pgp::ensure_builtin_keys()
    {
        eprintln!(
            "{}: Failed to ensure builtin PGP keys: {}",
            "Warning".yellow(),
            e
        );
    }

    // After the builtin keys: the set is verified against them.
    if let Some(dir) = &cli.archives {
        cmd::offline_set::activate(dir)?;
    }

    if is_hook_command && let Some(command) = &cli.command {
        let command_name = command_name(command);
        // For the crash reporter, as below.
        // SAFETY: Set at startup before worker threads do telemetry work.
        unsafe {
            std::env::set_var("ZOI_CRASH_COMMAND", command_name);
        }
        if let Some(result) = run_hook_command(command) {
            if let Err(e) = result {
                fail(command_name, &e);
            }
            return Ok(());
        }
    }

    let plugin_manager = crate::pkg::plugin::PluginManager::new()?;
    if !cli.command.as_ref().is_some_and(is_about_plugins)
        && let Err(e) = plugin_manager.load_all(cli.yes)
    {
        eprintln!("{}: Failed to load plugins: {}", "Warning".yellow(), e);
    }

    if let Some(command) = cli.command {
        if uses_project_registries(&command) {
            crate::project::config::apply_approved_registries();
        }
        let command_name = command_name(&command);
        // - The detached queue flusher delivers; it must never enqueue (and
        //   re-spawn) itself. The library reentrancy guard
        //   (`ZOI_TELEMETRY_FLUSHING`) backs this up.
        let is_flush_command = matches!(
            command,
            Commands::Telemetry {
                command: TelemetrySubcommand::Flush
            }
        );
        // Exposed to the crash reporter so panic envelopes can tag the
        // in-flight command. Set before dispatch, cleared afterwards.
        // SAFETY: Set at startup before worker threads do telemetry work.
        unsafe {
            std::env::set_var("ZOI_CRASH_COMMAND", command_name);
        }

        let needs_lock = needs_store_lock(&command);
        // `shell -p`, `exec` and `dev` also install packages into the store,
        // but they take the lock themselves around the install and cleanup
        // phases only, so it is not held while the user's program or shell
        // runs.

        if changes_the_system(&command)
            && let Err(e) = zoi_system::snapshot::refuse_in_snapshot()
        {
            fail(command_name, &e);
        }
        if needs_lock {
            zoi_core::progress::phase(zoi_core::progress::Phase::Resolve);
        }
        let _lock_guard = if needs_lock {
            Some(lock::acquire_lock()?)
        } else {
            None
        };
        // With the lock held no other Zoi is running a transaction, so an
        // unfinished one was interrupted. The commands that resolve one do
        // that themselves.
        if needs_lock
            && !lock::is_skipped()
            && !matches!(command, Commands::Transaction { .. })
        {
            if is_dry_run(&command) {
                cmd::transaction::warn_interrupted();
            } else {
                cmd::transaction::recover_interrupted();
            }
        }

        // `doctor` and `sync` see to them on their own.
        if !lock::is_skipped()
            && !matches!(
                command,
                Commands::Doctor(_) | Commands::Sync(_) | Commands::Helper(_)
            )
        {
            if needs_lock && !is_dry_run(&command) {
                cmd::database::repair();
            } else {
                cmd::database::warn_damaged();
            }
        }

        // What root installs is for everybody. A program the user starts
        // gets their own umask.
        let _umask = (crate::pkg::utils::is_effective_root()
            && !starts_programs(&command))
        .then(zoi_core::umask::SystemUmask::hold);

        // A closed terminal or window must not end these halfway.
        let unattended = (needs_lock
            || matches!(&command, Commands::Helper(helper)
            if !matches!(
                helper.command,
                cmd::helper::HelperCommands::HoldSystemLock
            ))
            || matches!(&command, Commands::System(system)
                if !system.is_interactive()))
        .then(crate::unattended::start);
        zoi_core::screen::end_when_unread(unattended.is_none());

        let result = match command {
            Commands::GenerateCompletions { shell } => {
                let mut cmd = Cli::command();
                let bin_name = cmd.get_name().to_string();
                let mut script = Vec::new();
                generate(shell, &mut cmd, bin_name, &mut script);
                // With package completion, as `zoi shell` installs it.
                let script = cmd::shell::post_process_completions(
                    shell,
                    String::from_utf8_lossy(&script).into_owned()
                );
                print!("{script}");
                Ok(())
            }
            // Already run above.
            Commands::Complete(_) | Commands::CommandNotFound(_) => Ok(()),
            Commands::Version => {
                cmd::version::run(BRANCH, STATUS, NUMBER, commit);
                Ok(())
            }
            Commands::About => {
                cmd::about::run(BRANCH, STATUS, NUMBER, commit);
                Ok(())
            }
            Commands::Info => cmd::info::run(BRANCH, STATUS, NUMBER, commit),
            Commands::Sync(SyncArgs {
                command,
                verbose,
                fallback,
                no_package_managers,
                force,
                full_history,
                local,
                frozen,
                scope,
                no_outdated,
                notice,
                output
            }) => {
                if let Some(dir) = output {
                    crate::pkg::sync::set_full_history(full_history);
                    cmd::sync::run_to_dir(&dir, verbose, fallback)
                } else if let Some(cmd) = command {
                    match cmd {
                        SyncCommands::Add { url } => {
                            cmd::sync::add_registry(&url)
                        }
                        SyncCommands::Remove { handle } => {
                            cmd::sync::remove_registry(&handle)
                        }
                        SyncCommands::List => cmd::sync::list_registries(),
                        SyncCommands::Set { url } => {
                            cmd::sync::set_registry(&url)
                        }
                    }
                } else if local {
                    plugin_manager.trigger_hook("on_pre_sync", None)?;
                    let res =
                        cmd::sync::run_local(verbose, fallback, force, frozen);
                    plugin_manager.trigger_hook_nonfatal("on_post_sync", None);
                    res
                } else {
                    plugin_manager.trigger_hook("on_pre_sync", None)?;
                    crate::pkg::sync::set_full_history(full_history);
                    let res = cmd::sync::run(
                        verbose,
                        fallback,
                        no_package_managers,
                        force,
                        scope
                    );
                    plugin_manager.trigger_hook_nonfatal("on_post_sync", None);
                    // What the new index offers for what is installed, as
                    // `zoi list --outdated` shows it.
                    res?;
                    if let Some(file) = notice {
                        cmd::update_notice::write(&file)?;
                    } else if !no_outdated {
                        cmd::list::show_outdated_after_sync();
                    }
                    Ok(())
                }
            }
            Commands::List(ListArgs {
                all,
                outdated,
                registry,
                repo,
                package_type,
                foreign,
                signed_by,
                sub_packages,
                json: true,
                ..
            }) => print_json(&cmd::list::report(
                all,
                outdated,
                registry.as_deref(),
                repo.as_deref(),
                package_type.as_deref(),
                foreign,
                signed_by.as_deref(),
                sub_packages
            )?),
            Commands::List(ListArgs {
                all,
                outdated,
                registry,
                repo,
                package_type,
                foreign,
                signed_by,
                names,
                completion,
                sub_packages,
                ..
            }) => cmd::list::run(
                all,
                outdated,
                registry.as_deref(),
                repo.as_deref(),
                package_type.as_deref(),
                foreign,
                signed_by.as_deref(),
                names,
                completion,
                sub_packages
            ),
            Commands::Show(ShowArgs {
                package_name,
                scope,
                json: true,
                ..
            }) => print_json(&cmd::show::report(
                &package_name,
                scope.map(Into::into)
            )?),
            Commands::Show(ShowArgs {
                package_name,
                raw,
                purl,
                versions,
                scope,
                ..
            }) => cmd::show::run(
                &package_name,
                raw,
                purl,
                versions,
                scope.map(Into::into)
            ),
            Commands::Pin(PinArgs {
                package,
                version,
                max,
                forbid,
                scope
            }) => match package.as_deref() {
                Some("list") | None
                    if version.is_none()
                        && max.is_none()
                        && !forbid
                        && scope.is_none() =>
                {
                    cmd::pin::list()
                }
                Some(package) => cmd::pin::run_lock(
                    package,
                    &cmd::pin::LockRequest {
                        version: version.as_deref(),
                        max: max.as_deref(),
                        forbid,
                        scope: scope.map(Into::into)
                    },
                    cli.yes
                ),
                None => Err(anyhow::anyhow!("Name a package to pin."))
            },
            Commands::Protect(ProtectArgs { packages, json }) => {
                let is_list = packages.is_empty() || packages == ["list"];
                match (is_list, json) {
                    (true, true) => print_json(&cmd::protect::report()?),
                    (true, false) => cmd::protect::list(),
                    (false, true) => {
                        Err(anyhow::anyhow!("--json is for 'zoi protect list'"))
                    }
                    (false, false) => cmd::protect::protect(&packages)
                }
            }
            Commands::Unprotect { packages } => {
                cmd::protect::unprotect(&packages)
            }
            Commands::Provides(ProvidesArgs {
                term,
                refresh,
                json: true
            }) => print_json(&cmd::provides::report(&term, refresh)?),
            Commands::Provides(ProvidesArgs { term, refresh, .. }) => {
                cmd::provides::run(&term, refresh)
            }
            Commands::Debuginfo(args) => cmd::debuginfo::run(args),
            Commands::Tree(TreeArgs {
                packages,
                reverse,
                all,
                optional
            }) => {
                if reverse {
                    cmd::tree::run_reverse(&packages)
                } else {
                    cmd::tree::run(&packages, optional, all)
                }
            }
            Commands::Unpin { package } => cmd::unpin::run(&package, cli.yes),
            Commands::Mark(MarkArgs {
                packages,
                as_dependency,
                as_explicit,
                scope
            }) => cmd::mark::run(
                &packages,
                as_dependency,
                as_explicit,
                scope.map(Into::into)
            ),
            Commands::Update(UpdateArgs {
                package_names,
                all,
                security,
                dry_run,
                explain,
                plan_json,
                verbose,
                interactive,
                scope,
                download_only,
                allow_broken,
                keep_deps
            }) => {
                let all = all || security;
                cmd::update::set_security_only(security);
                cmd::update::set_download_only(download_only);
                cmd::update::set_allow_broken(allow_broken);
                cmd::update::set_keep_deps(keep_deps);
                let mentions_firmware = all
                    && !plan_json
                    && !download_only
                    && matches!(scope, None | Some(InstallScope::System));
                cmd::update::run_scoped(
                    scope.map(Into::into),
                    all,
                    &package_names,
                    cli.yes,
                    dry_run,
                    explain,
                    plan_json,
                    verbose,
                    interactive
                )
                .map(|()| {
                    if mentions_firmware {
                        cmd::firmware::mention_updates();
                    }
                })
                .map_err(|e| cmd::ux::with_failure_hint("update", e))
            }
            Commands::Install(args) => args
                .run_with_plugins(cli.yes, Some(&plugin_manager))
                .map_err(|e| cmd::ux::with_failure_hint("install", e)),
            Commands::Uninstall(args) => args
                .run_with_plugins(cli.yes, Some(&plugin_manager))
                .map_err(|e| cmd::ux::with_failure_hint("uninstall", e)),
            Commands::Run { task_and_args } => {
                let (task, args) = match task_and_args.split_first() {
                    Some((task, args)) => (Some(task.as_str()), args),
                    None => (None, &[][..])
                };
                cmd::run::run(task, args)
            }
            Commands::Env(EnvArgs {
                env_alias,
                export_shell
            }) => cmd::env::run(env_alias.as_deref(), export_shell),
            Commands::Dev(DevArgs { run, repo }) => cmd::dev::run(run, repo),
            Commands::Upgrade(UpgradeArgs {
                check: true, json, ..
            }) => {
                let found = cmd::upgrade::check(BRANCH, STATUS, NUMBER)?;
                if json {
                    print_json(&found)
                } else {
                    cmd::upgrade::print_check(&found);
                    Ok(())
                }
            }
            Commands::Upgrade(UpgradeArgs {
                force, tag, branch, ..
            }) => {
                match cmd::upgrade::run(
                    BRANCH, STATUS, NUMBER, force, tag, branch
                ) {
                    Ok(()) => {
                        println!(
                            "\n{}",
                            "Zoi upgraded successfully! Please restart your \
                             shell for changes to take effect."
                                .green()
                        );
                        println!(
                            "\n{}: https://github.com/zillowe/zoi/blob/main/CHANGELOG.md",
                            "Changelog".cyan().bold()
                        );
                        println!(
                            "\n{}: To update shell completions, run 'zoi \
                             shell <your-shell>'.",
                            "Hint".cyan().bold()
                        );
                    }
                    Err(e) if e.to_string() == "already_on_latest" => {}
                    Err(e) if e.to_string() == "managed_by_package_manager" => {
                    }
                    Err(e) => return Err(e)
                }
                Ok(())
            }
            Commands::Autoremove(AutoremoveArgs {
                scope, json: true, ..
            }) => cmd::autoremove::plan(scope.map(Into::into))
                .and_then(|plan| print_json(&plan)),
            Commands::Autoremove(AutoremoveArgs {
                dry_run,
                scope,
                verbose,
                ..
            }) => {
                if verbose {
                    zoi_core::screen::show_details();
                }
                cmd::autoremove::run_scoped(
                    scope.map(Into::into),
                    cli.yes,
                    dry_run,
                    Some(&plugin_manager)
                )
            }
            Commands::Why(WhyArgs {
                package_name,
                scope
            }) => cmd::why::run(&package_name, scope.map(Into::into)),
            Commands::Owner { path } => cmd::owner::run(&path),
            Commands::Alt(ref args) => cmd::alt::run(args),
            Commands::Files(FilesArgs { package, scope }) => {
                cmd::files::run(&package, scope.map(Into::into))
            }
            Commands::History(HistoryArgs {
                verify,
                export,
                ndjson,
                json
            }) => cmd::history::run(verify, export, ndjson, json),
            Commands::Search(SearchArgs {
                search_term,
                registry,
                repo,
                package_type,
                tags,
                sort,
                files,
                refresh,
                sub_packages,
                json: true,
                ..
            }) => print_json(&cmd::search::report(
                &search_term,
                registry.as_deref(),
                repo.as_deref(),
                package_type.as_deref(),
                tags,
                &sort,
                files,
                refresh,
                sub_packages
            )?),
            Commands::Search(SearchArgs {
                search_term,
                registry,
                repo,
                package_type,
                tags,
                sort,
                files,
                refresh,
                interactive,
                sub_packages,
                ..
            }) => cmd::search::run(
                &search_term,
                registry.as_deref(),
                repo.as_deref(),
                package_type.as_deref(),
                tags,
                &sort,
                files,
                refresh,
                interactive,
                sub_packages
            ),
            Commands::Service(args) => cmd::service::run(args),
            Commands::Shell(ShellArgs {
                shell,
                // Already run above.
                hook: _,
                remove,
                scope,
                packages,
                run,
                verbose
            }) => {
                let target_shell = shell
                    .or_else(crate::pkg::utils::get_current_shell)
                    .unwrap_or(Shell::Bash);
                if remove {
                    cmd::shell::remove(target_shell, scope)
                } else if !packages.is_empty() {
                    cmd::shell::enter_ephemeral_shell(
                        &packages,
                        run,
                        verbose,
                        Some(&plugin_manager)
                    )
                } else {
                    cmd::shell::run(target_shell, scope)
                }
            }
            Commands::Exec(ExecArgs {
                bin,
                verbose,
                package_and_args
            }) => match package_and_args.split_first() {
                Some((source, args)) => {
                    cmd::exec::run(source, bin, args, verbose)
                }
                None => Err(anyhow::anyhow!("No package given to run"))
            },
            Commands::Download(DownloadArgs {
                packages,
                archive: _,
                source,
                output_dir,
                deps,
                check,
                for_distro,
                distro,
                profiles,
                platform,
                scope,
                db
            }) => {
                if deps {
                    cmd::download::run_deps(&cmd::download::DepsRequest {
                        packages,
                        output_dir,
                        for_distro,
                        distro,
                        profiles,
                        platform,
                        scope: scope.map(|s| match s {
                            SetupScope::User => crate::pkg::types::Scope::User,
                            SetupScope::System => {
                                crate::pkg::types::Scope::System
                            }
                        }),
                        db,
                        check,
                        yes: cli.yes,
                        verbose: false
                    })
                } else {
                    let download_type = if source {
                        cmd::download::DownloadType::Source
                    } else {
                        cmd::download::DownloadType::Archive
                    };
                    for package in &packages {
                        cmd::download::run_one(
                            package,
                            download_type,
                            output_dir.as_deref()
                        )?;
                    }
                    Ok(())
                }
            }
            Commands::Clone(CloneArgs { package, location }) => {
                cmd::clone::run(&package, location, cli.yes)
            }
            Commands::Cache { command } => match command {
                CacheCommands::Add { files } => cmd::cache::add(&files),
                CacheCommands::Clear { json: true, .. } => {
                    cmd::cache::store_plan().and_then(|plan| print_json(&plan))
                }
                CacheCommands::Clear {
                    dry_run,
                    store: true,
                    ..
                } => cmd::cache::clear_store(dry_run),
                CacheCommands::Clear { dry_run, .. } => {
                    cmd::cache::clear(dry_run)
                }
                CacheCommands::List => cmd::cache::list(),
                CacheCommands::Mirror { command } => match command {
                    CacheMirrorCommands::Add { url } => {
                        cmd::cache::add_mirror(&url)
                    }
                    CacheMirrorCommands::Remove { url } => {
                        cmd::cache::remove_mirror(&url)
                    }
                    CacheMirrorCommands::List => cmd::cache::list_mirrors()
                }
            },
            Commands::Transaction { command } => match command {
                TransactionCommands::List { json } => {
                    cmd::transaction::list(json)
                }
                TransactionCommands::Show { id } => cmd::transaction::show(&id),
                TransactionCommands::Files { id } => {
                    cmd::transaction::files(&id)
                }
                TransactionCommands::Commit { id } => {
                    cmd::transaction::commit(&id)
                }
                TransactionCommands::Undo {
                    id,
                    dry_run,
                    remove_protected
                } => {
                    crate::pkg::uninstall::protected::set_allowed(
                        remove_protected
                    );
                    cmd::transaction::undo(id.as_deref(), dry_run, cli.yes)
                }
            },
            Commands::Repo(args) => cmd::repo::run(args),
            Commands::Registry(args) => cmd::registry::run(args),
            Commands::Config(args) => cmd::config::run(args),
            Commands::Home(args) => cmd::home::run(args, cli.yes),
            Commands::System(args) => cmd::system::run(args, cli.yes),
            Commands::Telemetry { command } => {
                use cmd::telemetry::{CrashCommand, TelemetryCommand, run};
                let cmd = match command {
                    TelemetrySubcommand::Status => TelemetryCommand::Status,
                    TelemetrySubcommand::Enable => TelemetryCommand::Enable,
                    TelemetrySubcommand::Disable => TelemetryCommand::Disable,
                    TelemetrySubcommand::Show => TelemetryCommand::Show,
                    TelemetrySubcommand::Flush => TelemetryCommand::Flush,
                    TelemetrySubcommand::Crash { command } => {
                        TelemetryCommand::Crash(match command {
                            CrashSubcommand::List => CrashCommand::List,
                            CrashSubcommand::Show { file } => {
                                CrashCommand::Show { file }
                            }
                            CrashSubcommand::Send { file } => {
                                CrashCommand::Send { file, yes: cli.yes }
                            }
                            CrashSubcommand::Clear => {
                                CrashCommand::Clear { yes: cli.yes }
                            }
                        })
                    }
                };
                run(cmd)
            }
            Commands::Create(CreateArgs { source, app_name }) => {
                cmd::create::run(
                    cmd::create::CreateCommand { source, app_name },
                    cli.yes,
                    Some(&plugin_manager)
                )
            }
            Commands::Init { force } => cmd::init::run(cli.yes, force),
            Commands::Downgrade(DowngradeArgs {
                package,
                version,
                scope
            }) => cmd::downgrade::run(
                &package,
                version.as_deref(),
                scope.map(Into::into),
                cli.yes,
                Some(&plugin_manager)
            ),
            Commands::Extension(args) => {
                cmd::extension::run(args, cli.yes, Some(&plugin_manager))
            }
            Commands::Rollback(RollbackArgs { package, scope }) => {
                cmd::rollback::run(
                    &package,
                    scope.map(Into::into),
                    cli.yes,
                    Some(&plugin_manager)
                )
            }
            Commands::Man(ManArgs {
                package_name,
                upstream,
                raw,
                text,
                page,
                list
            }) => {
                if list {
                    cmd::man::list(&package_name, upstream, raw)
                } else {
                    let form = if text {
                        cmd::man::Form::Text
                    } else if raw {
                        cmd::man::Form::Source
                    } else {
                        cmd::man::Form::Viewer
                    };
                    cmd::man::run(
                        &package_name,
                        upstream,
                        form,
                        page.as_deref()
                    )
                }
            }
            Commands::Package(args) => cmd::package::run(args),
            Commands::Pgp(args) => cmd::pgp::run(args),
            Commands::Helper(args) => cmd::helper::run(args),
            Commands::Doctor(DoctorArgs {
                rebuild_db: true, ..
            }) => cmd::doctor::rebuild_db(),
            Commands::Doctor(DoctorArgs {
                fix: Some(DoctorFix::GhostDependents),
                ..
            }) => cmd::doctor::prune_dependents(),
            Commands::Doctor(DoctorArgs { json: true, .. }) => {
                print_json(&cmd::doctor::report())
            }
            Commands::Doctor(_) => cmd::doctor::run(),
            Commands::Audit(AuditArgs {
                all,
                registry,
                repo,
                json,
                for_distro,
                packages
            }) => {
                let vulnerable = match for_distro {
                    Some(name) => cmd::audit::run_for(&name, &packages, json),
                    None => {
                        cmd::audit::run(all, registry, repo.as_deref(), json)
                    }
                }?;
                if vulnerable {
                    std::process::exit(cmd::audit::VULNERABLE_EXIT_CODE);
                }
                Ok(())
            }
            Commands::External(args) => {
                let (cmd_name, cmd_args) =
                    if let Some((first, rest)) = args.split_first() {
                        (first, rest.to_vec())
                    } else {
                        return Err(anyhow::anyhow!("No command specified"));
                    };

                match plugin_manager.run_command(cmd_name, cmd_args) {
                    Ok(true) => Ok(()),
                    Ok(false) => {
                        let mut shadow_cmd = Cli::command().styles(styles);
                        shadow_cmd =
                            shadow_cmd.allow_external_subcommands(false);

                        let err = shadow_cmd
                            .clone()
                            .try_get_matches_from(std::env::args_os())
                            .err()
                            .unwrap_or_else(|| {
                                shadow_cmd.error(
                                    clap::error::ErrorKind::InvalidSubcommand,
                                    format!(
                                        "unrecognized subcommand '{cmd_name}'"
                                    )
                                )
                            });

                        let plugin_cmds = plugin_manager.list_commands()?;
                        if !plugin_cmds.is_empty() {
                            eprintln!(
                                "{}:",
                                "Available Plugin Commands".cyan().bold()
                            );
                            for (pcmd, pdesc) in plugin_cmds {
                                if pdesc.is_empty() {
                                    eprintln!("  {pcmd}");
                                } else {
                                    eprintln!(
                                        "  {:<12} {}",
                                        pcmd,
                                        pdesc.dimmed()
                                    );
                                }
                            }
                            eprintln!();
                        }

                        err.exit();
                    }
                    Err(e) => Err(e)
                }
            }
        };

        // `process::exit` below would lose the last messages.
        let changes = unattended.is_some();
        drop(unattended);
        // Without its output, only what changes something did its work.
        let result = match zoi_core::screen::lost_output() {
            Some(e) if !changes => result.and(Err(anyhow::Error::new(e)
                .context("The output could not be written"))),
            Some(e) => {
                eprintln!(
                    "{} Some of the output could not be written: {e}",
                    "Warning:".yellow().bold()
                );
                result
            }
            None => result
        };

        // SAFETY: Paired with the `set_var` above; no telemetry worker reads
        // this after dispatch completes.
        unsafe {
            std::env::remove_var("ZOI_CRASH_COMMAND");
        }

        if let Err(e) = result {
            fail(command_name, &e);
        }
        // Daily active-user ping (at most one per 24h, no command identity
        // attached). Queued to disk with a detached flusher, so this never
        // blocks on the network. Failures are deliberately excluded here;
        // they go to Sentry. Telemetry failures must never break the CLI, so
        // the outcome is ignored.
        if !is_flush_command {
            let _ = zoi_telemetry::posthog_capture_dau_ping();
        }
    }
    Ok(())
}

/// Whether `command` changes the packages installed for the system: it is
/// refused in a booted snapshot before it looks for anything. One that finds
/// out later which packages it is about is refused by
/// [`cmd::snapshot::PreSnapshot::take`].
fn changes_the_system(command: &Commands) -> bool {
    let scope = match command {
        Commands::Install(args) if args.local || args.global => return false,
        Commands::Uninstall(args) if args.local || args.global => return false,
        Commands::Install(args) => args.scope,
        Commands::Uninstall(args) => args.scope,
        Commands::Update(args) => args.scope,
        Commands::Autoremove(args) => args.scope,
        Commands::Downgrade(args) => args.scope,
        Commands::Rollback(args) => args.scope,
        Commands::Mark(args) => args.scope,
        Commands::Pin(_) | Commands::Unpin { .. } => None,
        _ => return false
    };
    let scope = scope.map_or_else(
        zoi_core::utils::resolve_fallback_scope,
        crate::pkg::types::Scope::from
    );
    scope == crate::pkg::types::Scope::System
        && needs_store_lock(command)
        && !is_dry_run(command)
}

/// Whether `command` only shows what it would change.
fn is_dry_run(command: &Commands) -> bool {
    match command {
        Commands::Install(args) => args.dry_run,
        Commands::Uninstall(args) => args.dry_run,
        Commands::Update(UpdateArgs { dry_run, .. })
        | Commands::Autoremove(AutoremoveArgs { dry_run, .. })
        | Commands::Cache {
            command: CacheCommands::Clear { dry_run, .. }
        } => *dry_run,
        _ => false
    }
}

/// Whether `command` changes the store for the whole of its run, so that it
/// holds the lock no other Zoi can have at the same time.
fn needs_store_lock(command: &Commands) -> bool {
    match command {
        Commands::Install { .. }
        | Commands::Uninstall { .. }
        | Commands::Update(_)
        | Commands::Autoremove(_)
        | Commands::Rollback(_)
        | Commands::Downgrade(_)
        | Commands::Mark(_)
        | Commands::Unpin { .. }
        | Commands::Doctor(
            DoctorArgs {
                rebuild_db: true, ..
            }
            | DoctorArgs { fix: Some(_), .. }
        )
        | Commands::Cache {
            command: CacheCommands::Clear { store: true, .. }
        }
        | Commands::Transaction {
            command:
                TransactionCommands::Undo { dry_run: false, .. }
                | TransactionCommands::Commit { .. }
        } => true,
        // Without a package, or for `list`, the locks are only shown.
        Commands::Pin(PinArgs { package, .. }) => {
            package.as_ref().is_some_and(|package| package != "list")
        }
        Commands::Home(home) => home.needs_lock(),
        Commands::Package(package) => package.needs_lock(),
        _ => false
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Commands, DowngradeArgs, ExecArgs};

    /// The arguments of all commands are built each time Zoi starts. In one
    /// function, without optimizations, they took more than the 2 MB of a
    /// test's thread: a command with many has a struct of its own for them.
    #[test]
    fn the_command_line_needs_little_stack() {
        let parse = || {
            Cli::try_parse_from(["zoi", "update", "--all", "--keep-deps"])
                .is_ok_and(|cli| cli.command.is_some())
        };
        let parsed = std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(parse)
            .expect("a thread")
            .join()
            .expect("it fits");
        assert!(parsed);
    }

    #[test]
    fn a_change_of_the_systems_packages_is_seen_early() {
        let changes = |argv: &[&str]| {
            Cli::try_parse_from(["zoi"].iter().chain(argv))
                .expect("arguments should parse")
                .command
                .is_some_and(|command| super::changes_the_system(&command))
        };
        for command in [
            ["install", "vim"],
            ["uninstall", "vim"],
            ["update", "vim"],
            ["downgrade", "vim"],
            ["rollback", "vim"]
        ] {
            let with = |more: &[&'static str]| {
                changes(
                    &command.iter().chain(more).copied().collect::<Vec<_>>()
                )
            };
            assert!(with(&["--scope", "system"]), "{command:?}");
            assert!(!with(&["--scope", "user"]), "{command:?}");
        }
        assert!(!changes(&[
            "update",
            "--all",
            "--dry-run",
            "--scope",
            "system"
        ]));
        assert!(!changes(&["install", "vim", "--global"]));
        assert!(!changes(&["list"]));
    }

    /// Pressing Tab must not load plugins, whose trust prompt nobody sees.
    #[test]
    fn completion_runs_in_a_hook() {
        let hook = |argv: &[&str]| {
            Cli::try_parse_from(argv)
                .expect("arguments should parse")
                .command
                .is_some_and(|command| super::runs_in_a_hook(&command))
        };
        assert!(hook(&["zoi", "complete", "bash", "3", "zoi", "show", ""]));
        assert!(!hook(&["zoi", "show", "rust"]));
    }

    /// What counts as a hook command is also run as one, and nothing else.
    /// (The handler for missing commands ends the process, so not here.)
    #[test]
    fn hook_commands_run_without_the_full_startup() {
        let runs = |argv: &[&str]| {
            let command = Cli::try_parse_from(argv)
                .expect("arguments should parse")
                .command
                .expect("a command");
            let ran = super::run_hook_command(&command);
            assert_eq!(ran.is_some(), super::runs_in_a_hook(&command));
            ran.is_some_and(|result| result.is_ok())
        };
        assert!(runs(&["zoi", "shell", "--hook", "bash"]));
        assert!(runs(&["zoi", "complete", "bash", "0", "zoi"]));
        assert!(!runs(&["zoi", "shell", "bash"]));
        assert!(!runs(&["zoi", "env"]));
    }

    /// Removing needs to know which shell, and does nothing else.
    #[test]
    fn shell_remove_names_a_shell() {
        let parses = |argv: &[&str]| Cli::try_parse_from(argv).is_ok();
        assert!(parses(&["zoi", "shell", "--remove", "bash"]));
        assert!(parses(&["zoi", "shell", "zsh", "--remove"]));
        assert!(!parses(&["zoi", "shell", "--remove"]));
        assert!(!parses(&["zoi", "shell", "bash", "--remove", "--hook"]));
        assert!(!parses(&["zoi", "shell", "bash", "--remove", "-p", "eza"]));
    }

    /// Only installing changes the store for the whole of a `zoi package`
    /// command, so only that holds its lock throughout.
    #[test]
    fn package_builds_do_not_hold_the_store_lock() {
        let locks = |argv: &[&str]| {
            let cli =
                Cli::try_parse_from(argv).expect("arguments should parse");
            matches!(
                &cli.command,
                Some(Commands::Package(package)) if package.needs_lock()
            )
        };
        assert!(locks(&["zoi", "package", "install", "a.zpa"]));
        assert!(!locks(&["zoi", "package", "build", "a.pkg.lua"]));
        assert!(!locks(&["zoi", "package", "lint", "a.zpa"]));
    }

    /// Showing what an undo would do needs no lock, and showing what an
    /// install would do undoes no interrupted transaction.
    #[test]
    fn dry_runs_change_nothing() {
        let command = |argv: &[&str]| {
            Cli::try_parse_from(argv)
                .expect("arguments should parse")
                .command
                .expect("a command")
        };
        let undo = command(&["zoi", "transaction", "undo", "--dry-run"]);
        assert!(!super::needs_store_lock(&undo));
        let undo = command(&["zoi", "transaction", "undo"]);
        assert!(super::needs_store_lock(&undo));
        for argv in [
            &["zoi", "install", "rust", "--dry-run"][..],
            &["zoi", "update", "--all", "--dry-run"],
            &["zoi", "autoremove", "--dry-run"],
            &["zoi", "uninstall", "rust", "--dry-run"],
            &["zoi", "cache", "clear", "--store", "--dry-run"]
        ] {
            assert!(super::is_dry_run(&command(argv)), "{argv:?}");
        }
        for argv in [
            &["zoi", "home", "apply", "--dry-run"][..],
            &["zoi", "home", "apply", "--dry-run", "--json"],
            &["zoi", "home", "edit", "-", "--dry-run"],
            &["zoi", "home", "diff"],
            &["zoi", "home", "generations"],
            &["zoi", "home", "rollback", "--dry-run"],
            &["zoi", "home", "show"]
        ] {
            assert!(!super::needs_store_lock(&command(argv)), "{argv:?}");
        }
        let apply = command(&["zoi", "home", "apply"]);
        assert!(super::needs_store_lock(&apply));
        assert!(!super::is_dry_run(&command(&["zoi", "install", "rust"])));
        let rebuild = command(&["zoi", "doctor", "--rebuild-db"]);
        assert!(super::needs_store_lock(&rebuild));
        assert!(!super::needs_store_lock(&command(&["zoi", "doctor"])));
    }

    /// The commands that change pins and install reasons read and write the
    /// same files as an install.
    #[test]
    fn commands_that_change_installed_packages_hold_the_store_lock() {
        let locks = |argv: &[&str]| {
            Cli::try_parse_from(argv)
                .expect("arguments should parse")
                .command
                .is_some_and(|command| super::needs_store_lock(&command))
        };
        assert!(locks(&["zoi", "install", "rust"]));
        assert!(locks(&["zoi", "mark", "--as-dependency", "rust"]));
        assert!(locks(&["zoi", "pin", "rust", "1.0.0"]));
        assert!(locks(&["zoi", "unpin", "rust"]));
        assert!(!locks(&["zoi", "pin"]));
        assert!(!locks(&["zoi", "pin", "list"]));
        assert!(!locks(&["zoi", "show", "rust"]));
    }

    /// The task and its arguments `zoi run` parsed from `argv`.
    fn parse_run(argv: &[&str]) -> Vec<String> {
        let cli =
            Cli::try_parse_from(argv).expect("run arguments should parse");
        let Some(Commands::Run { task_and_args }) = cli.command else {
            panic!("expected the run command");
        };
        task_and_args
    }

    /// The `--bin`, `--verbose`, package and arguments `zoi exec` parsed
    /// from `argv`.
    fn parse_exec(argv: &[&str]) -> (Option<String>, bool, Vec<String>) {
        let cli =
            Cli::try_parse_from(argv).expect("exec arguments should parse");
        let Some(Commands::Exec(ExecArgs {
            bin,
            verbose,
            package_and_args
        })) = cli.command
        else {
            panic!("expected the exec command");
        };
        (bin, verbose, package_and_args)
    }

    /// Everything after the task name goes to the task, flags included.
    #[test]
    fn run_passes_flags_to_the_task() {
        assert_eq!(
            parse_run(&["zoi", "run", "test", "--release", "-x", "value"]),
            ["test", "--release", "-x", "value"]
        );
    }

    /// Even Zoi's own flags go to the task when they follow it.
    #[test]
    fn run_passes_zoi_flags_after_the_task() {
        for flag in ["-h", "--help", "-y", "--offline", "--", "-v"] {
            assert_eq!(
                parse_run(&["zoi", "run", "echo", flag, "hi"]),
                ["echo", flag, "hi"],
                "{flag} should reach the task"
            );
        }
        assert_eq!(parse_run(&["zoi", "run"]), Vec::<String>::new());
    }

    /// Everything after the package goes to the binary, flags included,
    /// while `zoi exec`'s own flags still work before the package.
    #[test]
    fn exec_passes_flags_to_the_binary() {
        let (bin, verbose, rest) = parse_exec(&[
            "zoi",
            "exec",
            "--bin",
            "rg",
            "ripgrep",
            "--version",
            "-v"
        ]);
        assert_eq!(bin.as_deref(), Some("rg"));
        assert!(!verbose);
        assert_eq!(rest, ["ripgrep", "--version", "-v"]);
    }

    /// Flags `zoi exec` knows go to the binary when they follow the
    /// package, even as its first argument.
    #[test]
    fn exec_passes_zoi_flags_after_the_package() {
        for flag in [
            "-h",
            "--help",
            "-v",
            "--verbose",
            "-y",
            "--bin",
            "--offline",
            "--"
        ] {
            let (bin, verbose, rest) =
                parse_exec(&["zoi", "exec", "./pkg.lua", flag, "x"]);
            assert_eq!(bin, None, "{flag}");
            assert!(!verbose, "{flag}");
            assert_eq!(rest, ["./pkg.lua", flag, "x"], "{flag}");
        }
        let (bin, verbose, rest) =
            parse_exec(&["zoi", "exec", "-v", "--bin", "a", "pkg", "-v"]);
        assert_eq!(bin.as_deref(), Some("a"));
        assert!(verbose);
        assert_eq!(rest, ["pkg", "-v"]);
    }

    /// A link named after a tool runs that tool, whatever the name is; Zoi's
    /// own names, and the name of its own file, start Zoi.
    #[test]
    fn only_shims_run_a_tool() {
        let zoi_file = std::path::Path::new("/usr/bin/zoi");
        let shim = |program: &str| {
            super::shim_name_for(
                std::path::Path::new(program),
                "zoi",
                Some(zoi_file)
            )
        };
        for tool in ["node", "targetcli", "zoi-foo", "zoid"] {
            assert_eq!(
                shim(&format!("/home/u/.zoi/bin/{tool}")).as_deref(),
                Some(tool)
            );
        }
        assert_eq!(shim("zoi"), None);
        assert_eq!(shim("./zoi-linux-amd64"), None);
        assert_eq!(shim("/tmp/zoi-macos-arm64"), None);

        // A copy of Zoi under another name is no shim.
        let renamed = std::path::Path::new("/opt/zoi-1.40");
        assert_eq!(super::shim_name_for(renamed, "zoi", Some(renamed)), None);
    }

    /// `-y` works after every command, those that ask before undoing or
    /// deleting something included.
    #[test]
    fn the_short_yes_works_after_every_command() {
        for argv in [
            ["zoi", "transaction", "undo", "-y"].as_slice(),
            ["zoi", "transaction", "undo", "--yes"].as_slice(),
            ["zoi", "telemetry", "crash", "clear", "-y"].as_slice(),
            ["zoi", "telemetry", "crash", "send", "a.zoicrash", "-y"]
                .as_slice()
        ] {
            let cli =
                Cli::try_parse_from(argv).expect("arguments should parse");
            assert!(cli.yes, "{argv:?}");
        }
    }

    #[test]
    fn downgrade_takes_a_version() {
        let parse = |argv: &[&str]| {
            let cli =
                Cli::try_parse_from(argv).expect("arguments should parse");
            let Some(Commands::Downgrade(DowngradeArgs {
                package,
                version,
                ..
            })) = cli.command
            else {
                panic!("expected the downgrade command");
            };
            (package, version)
        };
        assert_eq!(
            parse(&["zoi", "downgrade", "foo", "1.0"]),
            ("foo".to_string(), Some("1.0".to_string()))
        );
        assert_eq!(
            parse(&["zoi", "downgrade", "foo"]),
            ("foo".to_string(), None)
        );
    }

    /// `--accept-advisory` can be anywhere, and several times.
    #[test]
    fn advisories_are_accepted_by_id() {
        let cli = Cli::try_parse_from([
            "zoi",
            "--accept-advisory",
            "ZSA-1",
            "install",
            "foo",
            "--accept-advisory",
            "ZSA-2"
        ]);
        // clap takes a global option's last place when it is in both.
        let accepted = cli.expect("arguments should parse").accept_advisory;
        assert!(accepted.contains(&"ZSA-2".to_string()), "{accepted:?}");
        let cli = Cli::try_parse_from([
            "zoi",
            "update",
            "--all",
            "--allow-broken",
            "--accept-advisory",
            "ZSA-1",
            "--accept-advisory",
            "ZSA-2"
        ]);
        let accepted = cli.expect("arguments should parse").accept_advisory;
        assert_eq!(accepted, ["ZSA-1", "ZSA-2"]);
    }

    /// What removes something says so as JSON only with `--dry-run`.
    #[test]
    fn plans_are_json_and_change_nothing() {
        let parses = |argv: &[&str]| Cli::try_parse_from(argv).is_ok();
        assert!(parses(&["zoi", "autoremove", "--dry-run", "--json"]));
        assert!(!parses(&["zoi", "autoremove", "--json"]));
        assert!(parses(&[
            "zoi",
            "cache",
            "clear",
            "--store",
            "--dry-run",
            "--json"
        ]));
        assert!(!parses(&["zoi", "cache", "clear", "--dry-run", "--json"]));
        assert!(!parses(&["zoi", "cache", "clear", "--store", "--json"]));
        assert!(parses(&["zoi", "doctor", "--json"]));
        assert!(parses(&["zoi", "doctor", "--fix", "ghost-dependents"]));
        assert!(!parses(&["zoi", "doctor", "--json", "--rebuild-db"]));
        assert!(!parses(&["zoi", "doctor", "--fix", "everything"]));
    }

    #[test]
    fn commands_for_an_installed_package_take_its_scope() {
        for command in [
            &["rollback", "a"][..],
            &["downgrade", "a", "1.0"],
            &["pin", "a"],
            &["mark", "a", "--as-explicit"],
            &["files", "a"],
            &["why", "a"],
            &["show", "a"]
        ] {
            let argv =
                ["zoi"].iter().chain(command).chain(&["--scope", "system"]);
            assert!(Cli::try_parse_from(argv).is_ok(), "{command:?}");
        }
    }

    /// An argument ends up in the shell's history and in `ps`.
    #[test]
    fn secrets_are_not_taken_as_arguments() {
        for command in ["hash", "encrypt", "import-key"] {
            let argv = ["zoi", "system", "secret", command];
            assert!(Cli::try_parse_from(argv).is_ok(), "{command}");
            assert!(
                Cli::try_parse_from(argv.iter().chain(&["hunter2"])).is_err(),
                "{command}"
            );
        }
    }
}
