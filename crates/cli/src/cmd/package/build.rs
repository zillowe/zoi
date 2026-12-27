//! Logic for the `package build` command.
//!
//! This module provides the functionality to build Zoi packages from their
//! definition files, handling dependencies, platforms, and isolation.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, ValueEnum};
use colored::Colorize;

/// How to attach a signature to a built artifact.
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum SignModeArg {
    /// Store the signature inside the archive.
    Embed,
    /// Write a legacy `.sig` sidecar next to the archive.
    File
}

impl From<SignModeArg> for zoi_core::types::SignMode {
    fn from(mode: SignModeArg) -> Self {
        match mode {
            SignModeArg::Embed => Self::Embed,
            SignModeArg::File => Self::File
        }
    }
}

/// Arguments for the `package build` command.
#[derive(Parser, Debug, Clone)]
pub struct BuildCommand {
    /// Path to the package file (e.g. path/to/name.pkg.lua)
    #[arg(required = true)]
    pub package_file: PathBuf,

    /// Report every dependency installed for the build on its own lines
    /// (downloaded, verified, installed) instead of summary progress bars
    #[arg(long)]
    pub verbose: bool,

    /// The type of package to build (e.g. 'source', 'pre-compiled').
    #[arg(long)]
    pub r#type: Option<String>,

    /// The platform to build for (e.g. 'linux-amd64', 'windows-arm64',
    /// 'current', or 'all' for every platform the package declares). Can be
    /// specified multiple times.
    #[arg(long, short, num_args = 1.., default_values_t = vec!["current".to_string()])]
    pub platform: Vec<String>,

    /// The sub-packages to build.
    #[arg(long, num_args = 1..)]
    pub sub: Option<Vec<String>>,

    /// Sign the package. Secret key file(s) to sign with, comma-separated (or
    /// env:VAR); encrypted keys are unlocked with `ZOI_SIGNING_PASSWORD`
    /// (`key#VAR` unlocks that key with the passphrase in `VAR`)
    #[arg(long)]
    pub sign: Option<String>,

    /// How to attach the signature when --sign is used. `embed` stores the
    /// signature inside the archive; `file` writes a legacy `.sig` sidecar.
    #[arg(long, value_enum, default_value_t = SignModeArg::Embed)]
    pub sign_mode: SignModeArg,

    /// Run each sub-package's `test()` on what its `package()` staged, during
    /// the build; a failing test fails the build
    #[arg(long)]
    pub test: bool,

    /// Directory to output the built package to
    #[arg(long, short = 'o')]
    pub output_dir: Option<PathBuf>,

    /// Automatically install build-time dependencies
    #[arg(long)]
    pub install_deps: bool,

    /// Override the package version
    #[arg(long)]
    pub version_override: Option<String>,

    /// Method to use for building ('native', 'bwrap', or 'docker')
    #[arg(long, default_value = "native")]
    pub method: String,

    /// Docker image to use when method is 'docker'
    #[arg(long)]
    pub image: Option<String>,

    /// Force root ownership (UID/GID 0) in the built archive
    #[arg(long)]
    pub fakeroot: bool,

    /// Build in a clean, isolated sysroot (implies bwrap).
    /// The base package (--root-package) and the package's build dependencies
    /// are installed into the sysroot. Only `zoi:` dependencies are allowed,
    /// including nested ones; host package managers are rejected.
    #[arg(long)]
    pub pure: bool,

    /// The base package to install when using --pure (default:
    /// @core/base:dev).
    #[arg(long, default_value = "@core/base:dev")]
    pub root_package: String,

    /// Skip creating an intermediate source bundle (.zsa) and build directly
    /// from the .pkg.lua file.
    #[arg(long)]
    pub no_zsa: bool,

    /// Keep the intermediate source bundle (.zsa) in the output directory
    /// instead of discarding it after the build.
    #[arg(long, conflicts_with = "no_zsa")]
    pub keep_zsa: bool,

    /// Build without a network: the sources are fetched and `prepare()` runs
    /// first, then `build()`, `package()` and `test()` in a sandbox without
    /// one. Needs --pure or --method bwrap. Recipes with
    /// `build_network = true` keep the network.
    #[arg(long, conflicts_with = "no_zsa")]
    pub offline_build: bool,

    /// Give a --pure build a secret, such as a key it signs with: the
    /// contents of FILE, readable at /run/zoi-secrets/NAME during the build
    /// only. Can be specified multiple times.
    #[arg(long, value_name = "NAME=FILE", requires = "pure")]
    pub secret: Vec<String>
}

/// Reads the `NAME=FILE` arguments of `--secret`: the names and the files,
/// which must exist.
///
/// # Errors
///
/// Returns an error if an argument has another form, a name has characters
/// other than letters, digits, `_`, `-` and `.`, or a file is missing.
pub fn parse_secrets(secrets: &[String]) -> Result<Vec<(String, PathBuf)>> {
    secrets
        .iter()
        .map(|secret| {
            let (name, file) = secret.split_once('=').ok_or_else(|| {
                anyhow::anyhow!("--secret needs NAME=FILE, not '{secret}'")
            })?;
            if name.is_empty()
                || name.starts_with('.')
                || !name.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
                })
            {
                return Err(anyhow::anyhow!(
                    "'{name}' is not a valid name for a secret"
                ));
            }
            let path = PathBuf::from(file);
            if !path.is_file() {
                return Err(anyhow::anyhow!(
                    "The file of the secret '{name}' does not exist: {file}"
                ));
            }
            Ok((name.to_string(), path.canonicalize()?))
        })
        .collect()
}

/// Run the package build command.
///
/// # Errors
///
/// Returns an error if the build fails, dependencies cannot be installed, or
/// the pure environment cannot be initialized.
pub fn run(args: BuildCommand) -> Result<()> {
    run_for(args, false)
}

/// Runs the build of `args`, which is one of `several` for different
/// platforms or the only one.
///
/// # Errors
///
/// See [`run`].
fn run_for(mut args: BuildCommand, several: bool) -> Result<()> {
    // A key that cannot sign (no passphrase, a wrong one) fails now, not
    // after the whole build.
    if let Some(keys) = &args.sign {
        zoi_core::pgp::check_signing_keys(keys)?;
    }

    let secrets = parse_secrets(&args.secret)?;
    if args.offline_build {
        let (offline, online) = split_by_network(&args)?;
        if offline.is_empty() {
            args.offline_build = false;
        } else if !online.is_empty() {
            // The recipe says something else for some of the platforms.
            let without = run_for(
                BuildCommand {
                    platform: offline,
                    ..args.clone()
                },
                true
            );
            let with = run_for(
                BuildCommand {
                    platform: online,
                    offline_build: false,
                    ..args
                },
                true
            );
            return without.and(with);
        }
    }

    // A package distributed only as its package file (`zpa = false`) has no
    // archives to publish: whoever installs it builds it on their own
    // machine (through `zoi install`, which does not go through this
    // command).
    if let Some(path) = args.package_file.to_str()
        && path.ends_with(".pkg.lua")
        && let Ok(pkg) = crate::pkg::lua::parser::parse_lua_package(
            path,
            args.version_override.as_deref(),
            None,
            true
        )
        && pkg.is_zpa_disabled()
    {
        println!(
            "{} Skipping '{}': it is only distributed as its package file \
             (zpa = false), so no archives are built for it. Installing it \
             builds it on the installing machine.",
            "::".bold().yellow(),
            pkg.name
        );
        return Ok(());
    }

    // Declared before the guard so the sysroot directory outlives it: the
    // guard (dropped first) clears the global sysroot, then the directory is
    // removed.
    let mut _temp_root = None;
    let mut _pure_guard = None;

    if args.pure {
        if args.method == "docker" {
            return Err(anyhow::anyhow!(
                "--pure is not compatible with --method docker"
            ));
        }
        args.method = "bwrap".to_string();

        let temp = PureSysroot::create()?;
        println!(
            "{} Initializing pure build environment in {}...",
            "::".bold().blue(),
            temp.path().display()
        );

        _pure_guard = Some(PureEnvGuard);
        // Makes it the sysroot, marked as ZoiOS so that Zoi uses /usr/bin
        // instead of /usr/local/bin: the root package and build deps land
        // where bwrap expects them. The mark is no /etc/os-release, which a
        // dependency may bring and would then collide with.
        zoi_system::distro::initialize_zoios_marker(temp.path(), false)?;
        let sysroot = temp.path().to_path_buf();
        // From here on, no dependency (including nested build dependencies
        // of source-built Zoi packages) may be installed by a host package
        // manager. Cleared again, with the sysroot, when the guard drops.
        crate::pkg::sysroot::set_host_managers_denied(true);
        _temp_root = Some(temp);

        // The sysroot starts without a registry: packages would still be
        // found through the host's, but not their prebuilt archives, so each
        // dependency of the root package was built from source, and failed
        // on its first non-Zoi build dependency. Copy the host's synced
        // registries in, and the built-in keys their archives are signed
        // with, as `zoi system distro build` does.
        crate::cmd::system::seed_target_registries()?;
        crate::pkg::pgp::ensure_builtin_keys()?;

        // Resolve dependencies in the target (ZoiOS sysroot) context, so
        // `SYSTEM.DISTRO` and friends match what the build will see. Fail
        // before populating the sysroot if any would come from the host.
        let dep_sets = collect_build_dependencies(&args, args.test)?;
        let all_deps: Vec<String> =
            dep_sets.iter().flatten().cloned().collect();
        let foreign =
            crate::pkg::package::build::non_zoi_dependencies(&all_deps)?;
        if !foreign.is_empty() {
            return Err(anyhow::anyhow!(
                "--pure builds can only use Zoi build dependencies, but this \
                 package declares: {}.\nThese would be installed on the host \
                 instead of the isolated sysroot. Declare them as Zoi \
                 packages (e.g. 'zoi:@core/<name>') or build without --pure.",
                foreign.join(", ")
            ));
        }

        // The root package (the base build environment) and the checked
        // build dependencies are installed into the sysroot together, as one
        // dependency graph, with or without --install-deps.
        install_dependency_sets(
            &dep_sets,
            Some(&args.root_package),
            args.verbose
        )?;
        // What the build finds is the packages' /etc/os-release, or else the
        // mark in its place.
        zoi_system::distro::finalize_zoios_marker(&sysroot, false)?;

        // Everything else, including bundling the `.zsa` (whose `prepare()`
        // fetches, patches and vendors the sources) and the tests, runs
        // inside the sysroot: on the host, `prepare()` would only find the
        // host's tools, not the build dependencies just installed.
        return crate::pkg::package::bwrap::run_pure(
            &crate::pkg::package::bwrap::SandboxedBuild {
                package_file: &args.package_file,
                build_type: args.r#type.as_deref(),
                platforms: &args.platform,
                sign_key: args.sign.as_deref(),
                sign_mode: args.sign_mode.into(),
                output_dir: args.output_dir.as_deref(),
                version_override: args.version_override.as_deref(),
                sub_packages: args.sub.clone(),
                fakeroot: args.fakeroot,
                // Already in the sysroot.
                install_deps: false,
                test: args.test,
                no_zsa: args.no_zsa,
                keep_zsa: args.keep_zsa,
                several,
                offline: args.offline_build,
                secrets: &secrets
            }
        );
    } else if args.install_deps {
        install_dependencies_for_build(&args, args.test)?;
    }

    // --test runs each sub-package's test() inside the build, on what its
    // package() staged, so the package is built once instead of a second
    // time in a separate test run first.

    let is_pkg_lua = args.package_file.to_string_lossy().ends_with(".pkg.lua");

    // The build type is resolved once, here, so the bundling stage (whose
    // prepare() fetches the sources) and the build stage (whose package()
    // stages them) agree on it.
    if args.r#type.is_none()
        && is_pkg_lua
        && let Some(path) = args.package_file.to_str()
    {
        let pkg = crate::pkg::lua::parser::parse_lua_package(
            path,
            args.version_override.as_deref(),
            None,
            true
        )?;
        args.r#type = crate::pkg::package::build::resolve_build_type(
            None, &pkg.types, &pkg.name
        )?;
    }

    // A missing output directory is created up front rather than failing
    // once the archives are written.
    if let Some(dir) = &args.output_dir {
        std::fs::create_dir_all(dir)?;
    }

    // Docker and Bubblewrap builds run `zoi package build` again inside the
    // container, which bundles the `.zsa` there: bundling on the host would
    // run the package's prepare() on the host.
    if args.offline_build
        || is_pkg_lua && (args.method == "docker" || args.method == "bwrap")
    {
        return run_isolated(&args, several);
    }

    // Two-stage build: bundle the package into a .zsa source archive first,
    // then build the distributable .zpa from that archive. --no-zsa opts
    // out and builds directly from the source.
    if !args.no_zsa && is_pkg_lua {
        return build_from_bundles(&args);
    }

    crate::pkg::package::build::run(
        &args.package_file,
        args.r#type.as_deref(),
        &args.platform,
        args.sign.as_deref(),
        args.sign_mode.into(),
        args.output_dir.as_deref(),
        args.version_override.as_deref(),
        args.sub,
        false,
        &args.method,
        args.image.as_deref(),
        args.fakeroot,
        args.install_deps,
        args.test
    )
}

/// The platforms of the build `args` ask for with `--offline-build`: those
/// that can do without a network, and those for which the recipe says that it
/// needs one.
///
/// # Errors
///
/// Returns an error if the build does not run in a sandbox of Zoi's, or the
/// recipe cannot be read.
pub fn split_by_network(
    args: &BuildCommand
) -> Result<(Vec<String>, Vec<String>)> {
    if args.method == "docker" || !args.pure && args.method != "bwrap" {
        return Err(anyhow::anyhow!(
            "--offline-build needs a sandbox: add --pure or --method bwrap"
        ));
    }
    let path = args.package_file.to_str().ok_or_else(|| {
        anyhow::anyhow!(
            "Path contains invalid UTF-8 characters: {}",
            args.package_file.display()
        )
    })?;
    let platforms = crate::pkg::package::build::platforms_to_build(
        &args.package_file,
        &args.platform,
        &crate::pkg::utils::get_platform()?,
        args.version_override.as_deref()
    )?;
    let (mut offline, mut online) = (Vec::new(), Vec::new());
    for platform in platforms {
        let pkg = crate::pkg::lua::parser::parse_lua_package_for_platform(
            path,
            &platform,
            args.version_override.as_deref(),
            None,
            true
        )?;
        if pkg.build_network == Some(true) {
            println!(
                "{} '{}' needs the network while it builds for {platform} \
                 (build_network = true): building without --offline-build.",
                "::".bold().yellow(),
                pkg.name
            );
            online.push(platform);
        } else {
            offline.push(platform);
        }
    }
    Ok((offline, online))
}

/// Bundles and builds a `.pkg.lua` for each of its platforms. Every platform
/// gets a bundle of its own: `sources` and `prepare()` may fetch other files
/// for each.
///
/// # Errors
///
/// Returns an error if a platform fails. The others are still built.
fn build_from_bundles(args: &BuildCommand) -> Result<()> {
    let platforms = crate::pkg::package::build::platforms_to_build(
        &args.package_file,
        &args.platform,
        &crate::pkg::utils::get_platform()?,
        args.version_override.as_deref()
    )?;
    let [platform] = platforms.as_slice() else {
        let mut failed = Vec::new();
        for platform in &platforms {
            if let Err(e) = build_from_bundle(args, platform, true) {
                eprintln!("{} {platform}: {e:#}", "Error:".red().bold());
                failed.push(platform.as_str());
            }
        }
        if failed.is_empty() {
            return Ok(());
        }
        return Err(anyhow::anyhow!(
            "The build failed for {}",
            failed.join(", ")
        ));
    };
    build_from_bundle(args, platform, false)
}

/// Bundles a `.pkg.lua` for `platform` and builds that bundle. It is
/// temporary, unless `--keep-zsa` copies it to the output directory once the
/// build succeeds, with the platform in its name when there are `several`.
///
/// # Errors
///
/// Returns an error if bundling or building fails.
fn build_from_bundle(
    args: &BuildCommand,
    platform: &str,
    several: bool
) -> Result<()> {
    let temp =
        crate::pkg::package::scratch::ScratchDir::create("zoi-build-zsa-")?;
    println!("{} Bundling source archive...", "::".bold().blue());
    // The output directory may sit in the package directory: never bundle
    // it (or the archives of earlier builds in it).
    let exclude: Vec<PathBuf> = args.output_dir.iter().cloned().collect();
    let zsa_path = crate::pkg::package::bundle::run_for_platform(
        &args.package_file,
        Some(temp.path()),
        None,
        args.sign_mode.into(),
        args.version_override.as_deref(),
        args.r#type.as_deref(),
        &exclude,
        platform
    )?;
    // Empty for a package that is not distributed as a bundle.
    let bundled = !zsa_path.as_os_str().is_empty();
    if bundled {
        println!("{} Building from source bundle...", "::".bold().blue());
    }
    // Without --output-dir the archives go next to the recipe, not next to
    // the temporary bundle.
    let output_dir = args.output_dir.clone().unwrap_or_else(|| {
        crate::pkg::package::bundle::package_dir(&args.package_file)
    });

    crate::pkg::package::build::run(
        if bundled {
            &zsa_path
        } else {
            &args.package_file
        },
        args.r#type.as_deref(),
        &[platform.to_string()],
        args.sign.as_deref(),
        args.sign_mode.into(),
        Some(&output_dir),
        args.version_override.as_deref(),
        args.sub.clone(),
        false,
        &args.method,
        args.image.as_deref(),
        args.fakeroot,
        args.install_deps,
        args.test
    )?;

    if args.keep_zsa
        && bundled
        && let Some(stem) = zsa_path.file_stem()
    {
        let mut name = stem.to_os_string();
        if several {
            name.push(format!("-{platform}"));
        }
        name.push(".zsa");
        let dest = output_dir.join(name);
        std::fs::copy(&zsa_path, &dest)?;
        println!(
            "{} Kept source bundle: {}",
            "::".bold().blue(),
            dest.display()
        );
    }
    Ok(())
}

/// Builds a `.pkg.lua` with `--method docker` or `--method bwrap` (without
/// `--pure`).
///
/// Nothing of the package runs on the host: the inner `zoi package build`
/// bundles the `.zsa` (running `prepare()`) inside the container, and
/// `--no-zsa` and `--keep-zsa` are passed on to it. `several` is whether this
/// is one of several builds for different platforms (Bubblewrap only).
///
/// # Errors
///
/// Returns an error if no image is given for Docker, or the isolated build
/// fails.
fn run_isolated(args: &BuildCommand, several: bool) -> Result<()> {
    if args.method != "docker" {
        return crate::pkg::package::bwrap::run(
            &crate::pkg::package::bwrap::SandboxedBuild {
                package_file: &args.package_file,
                build_type: args.r#type.as_deref(),
                platforms: &args.platform,
                sign_key: args.sign.as_deref(),
                sign_mode: args.sign_mode.into(),
                output_dir: args.output_dir.as_deref(),
                version_override: args.version_override.as_deref(),
                sub_packages: args.sub.clone(),
                fakeroot: args.fakeroot,
                install_deps: args.install_deps,
                test: args.test,
                no_zsa: args.no_zsa,
                keep_zsa: args.keep_zsa,
                several,
                offline: args.offline_build,
                secrets: &[]
            }
        );
    }

    let mut inner_args = Vec::new();
    if args.no_zsa {
        inner_args.push("--no-zsa".to_string());
    }
    if args.keep_zsa {
        inner_args.push("--keep-zsa".to_string());
    }
    let image = args.image.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "An image must be specified when using the 'docker' build method."
        )
    })?;
    crate::pkg::package::docker::run(
        &args.package_file,
        args.r#type.as_deref(),
        &args.platform,
        args.sign.as_deref(),
        args.sign_mode.into(),
        args.output_dir.as_deref(),
        args.version_override.as_deref(),
        args.sub.clone(),
        image,
        args.fakeroot,
        args.install_deps,
        args.test,
        &inner_args
    )
}

/// Clears the global sysroot and the host package manager restriction set up
/// for a `--pure` build, on every exit path.
struct PureEnvGuard;

/// The name of the file in a `--pure` sysroot recording the process that
/// made it, so a later build can tell an abandoned one (Ctrl-C) from one in
/// use.
const PURE_OWNER_FILE: &str = ".zoi-pure-owner";

/// A `--pure` build's sysroot directory, removed when dropped.
///
/// Packages install read-only directories (`ca-certificates`' extracted
/// `cadir`), which a plain recursive removal cannot empty, so the sysroot
/// was left behind after every build; this makes directories writable
/// first.
struct PureSysroot {
    /// The sysroot directory.
    path: PathBuf
}

impl PureSysroot {
    /// Creates a sysroot directory: in `$TMPDIR` when set, otherwise in
    /// `/var/tmp`, on disk (a sysroot and the build tree inside it can take
    /// gigabytes, and `/tmp` is often in memory). Sysroots of earlier builds
    /// whose process is gone are removed first.
    fn create() -> Result<Self> {
        let base = pure_sysroot_base();
        remove_abandoned_sysroots(&base);
        let path = tempfile::Builder::new()
            .prefix("zoi-pure-")
            .tempdir_in(&base)?
            .keep();
        std::fs::write(
            path.join(PURE_OWNER_FILE),
            std::process::id().to_string()
        )?;
        Ok(Self { path })
    }

    /// The sysroot directory.
    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for PureSysroot {
    fn drop(&mut self) {
        remove_tree(&self.path);
    }
}

/// Where `--pure` sysroots are made (see [`PureSysroot::create`]).
fn pure_sysroot_base() -> PathBuf {
    if std::env::var_os("TMPDIR").is_some() {
        return std::env::temp_dir();
    }
    let var_tmp = PathBuf::from("/var/tmp");
    if tempfile::tempfile_in(&var_tmp).is_ok() {
        return var_tmp;
    }
    std::env::temp_dir()
}

/// Removes the sysroots in `base` that earlier `--pure` builds of this user
/// left behind (interrupted with Ctrl-C, say): those whose recorded process
/// no longer runs. Ones in use, or without a record, are left alone.
fn remove_abandoned_sysroots(base: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().starts_with("zoi-pure-") {
            continue;
        }
        let Some(pid) = std::fs::read_to_string(path.join(PURE_OWNER_FILE))
            .ok()
            .and_then(|pid| pid.trim().parse::<i32>().ok())
        else {
            continue;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mine = entry
                .metadata()
                .is_ok_and(|meta| meta.uid() == nix::unistd::getuid().as_raw());
            let gone = matches!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
                Err(nix::errno::Errno::ESRCH)
            );
            if mine && gone {
                remove_tree(&path);
            }
        }
        #[cfg(not(unix))]
        let _ = pid;
    }
}

/// Removes `path` and everything in it, first making its directories
/// writable (and searchable) by their owner, which a read-only directory
/// otherwise prevents. Errors are ignored: this is cleanup.
fn remove_tree(path: &std::path::Path) {
    #[cfg(unix)]
    for entry in walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_dir())
    {
        // walkdir 3 has its own `Permissions`, with its own extension trait.
        use std::os::unix::fs::PermissionsExt as _;

        use walkdir::os::unix::PermissionsExt as _;
        if let Ok(meta) = entry.metadata() {
            let mode = meta.permissions().mode();
            if mode & 0o700 != 0o700 {
                let _ = std::fs::set_permissions(
                    entry.path(),
                    std::fs::Permissions::from_mode(mode | 0o700)
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(path);
}

impl Drop for PureEnvGuard {
    fn drop(&mut self) {
        crate::pkg::sysroot::set_host_managers_denied(false);
        crate::pkg::sysroot::clear_sysroot();
    }
}

/// Install dependencies required for building the package.
///
/// # Errors
///
/// Returns an error if dependency installation fails or the platform cannot be
/// determined.
pub fn install_dependencies_for_build(
    args: &BuildCommand,
    include_test: bool
) -> Result<()> {
    install_dependency_sets(
        &collect_build_dependencies(args, include_test)?,
        None,
        args.verbose
    )
}

/// Install per-platform dependency sets, each as one dependency graph
/// together with `root` (a `--pure` build's base environment), when given.
///
/// Each platform is resolved on its own, so a package required with
/// different versions on different platforms is checked against every
/// requirement instead of only the first one seen. Optional dependencies
/// stay out: a build gets exactly what it declares, and an optional entry
/// can point back at its own package (`glib2:main` -> `glib2:devel` ->
/// `glib2:main`).
fn install_dependency_sets(
    dep_sets: &[Vec<String>],
    root: Option<&str>,
    verbose: bool
) -> Result<()> {
    if root.is_none() && dep_sets.iter().all(Vec::is_empty) {
        return Ok(());
    }

    let _lock = crate::pkg::lock::acquire_lock()?;
    // As for `zoi install`, but only here: the build itself changes nothing
    // and ends with the terminal or at Ctrl+C.
    let _unattended = crate::unattended::start();
    let _interrupts = crate::interrupt::start();
    println!(
        "{} Installing the build environment and build dependencies...",
        "::".bold().blue()
    );
    let scope = if crate::pkg::sysroot::get_sysroot().is_some() {
        crate::pkg::types::Scope::System
    } else {
        crate::pkg::types::Scope::User
    };
    let empty = [Vec::new()];
    let sets: &[Vec<String>] = if dep_sets.is_empty() {
        &empty
    } else {
        dep_sets
    };
    crate::pkg::install::build_deps::with_steps(scope, || {
        for dep_strings in sets {
            let strings: Vec<&str> = root
                .into_iter()
                .chain(dep_strings.iter().map(String::as_str))
                .collect();
            let deps = strings
                .iter()
                .map(|dep_str| {
                    crate::pkg::dependencies::parse_dependency_string(dep_str)
                })
                .collect::<Result<Vec<_>>>()?;
            crate::pkg::install::dep_install::install_zoi_dependencies(
                &deps, "build", scope, true, verbose
            )?;
        }
        Ok(())
    })
}

/// Collect the build (and optionally test) dependency strings declared by the
/// package, one de-duplicated set per requested platform.
///
/// Test dependencies are collected even when a platform declares no build
/// dependencies.
///
/// # Errors
///
/// Returns an error if the platform cannot be determined or the package
/// definition fails to parse.
pub fn collect_build_dependencies(
    args: &BuildCommand,
    include_test: bool
) -> Result<Vec<Vec<String>>> {
    let mut dep_sets = Vec::new();
    for platform in &args.platform {
        let current_platform = if platform == "current" {
            crate::pkg::utils::get_platform()?
        } else {
            platform.clone()
        };

        let mut dep_strings =
            crate::pkg::package::build::get_build_dependencies(
                &args.package_file,
                args.r#type.as_deref(),
                &current_platform,
                args.version_override.as_deref(),
                false
            )?
            .unwrap_or_default();

        if include_test
            && let Some(test_deps) =
                crate::pkg::package::build::get_test_dependencies(
                    &args.package_file,
                    &current_platform,
                    args.version_override.as_deref(),
                    false
                )?
        {
            dep_strings.extend(test_deps);
        }

        let mut unique: Vec<String> = Vec::new();
        for dep in dep_strings {
            if !unique.contains(&dep) {
                unique.push(dep);
            }
        }
        dep_sets.push(unique);
    }
    Ok(dep_sets)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{PURE_OWNER_FILE, remove_abandoned_sysroots, remove_tree};

    /// A read-only directory (as `ca-certificates`' `cadir`) is removed with
    /// the rest; a plain recursive removal left it behind.
    #[cfg(unix)]
    #[test]
    fn read_only_directories_are_removed() {
        use std::os::unix::fs::PermissionsExt;

        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("zoi-pure-test");
        let cadir = root.join("etc/ca-certificates/extracted/cadir");
        std::fs::create_dir_all(&cadir).expect("mkdir");
        std::fs::write(cadir.join("cert.pem"), "cert").expect("write");
        std::fs::set_permissions(
            &cadir,
            std::fs::Permissions::from_mode(0o555)
        )
        .expect("chmod");

        remove_tree(&root);
        assert!(!root.exists());
    }

    /// Sysroots whose build process is gone are removed; one in use, and
    /// anything else in the directory, are left alone.
    #[cfg(unix)]
    #[test]
    fn only_abandoned_sysroots_are_removed() {
        let base = tempfile::tempdir().expect("tempdir");
        let abandoned = base.path().join("zoi-pure-abandoned");
        let in_use = base.path().join("zoi-pure-in-use");
        let unrecorded = base.path().join("zoi-pure-unrecorded");
        let other = base.path().join("something-else");
        for dir in [&abandoned, &in_use, &unrecorded, &other] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        // A process that has exited.
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("spawn true");
        let gone = child.id();
        child.wait().expect("wait");
        std::fs::write(abandoned.join(PURE_OWNER_FILE), gone.to_string())
            .expect("write");
        std::fs::write(
            in_use.join(PURE_OWNER_FILE),
            std::process::id().to_string()
        )
        .expect("write");

        remove_abandoned_sysroots(base.path());
        assert!(!abandoned.exists());
        assert!(in_use.exists());
        assert!(unrecorded.exists());
        assert!(other.exists());
    }
}
