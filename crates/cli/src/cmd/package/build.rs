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
#[derive(Parser, Debug)]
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
pub fn run(mut args: BuildCommand) -> Result<()> {
    // A key that cannot sign (no passphrase, a wrong one) fails now, not
    // after the whole build.
    if let Some(keys) = &args.sign {
        zoi_core::pgp::check_signing_keys(keys)?;
    }

    let secrets = parse_secrets(&args.secret)?;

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

        // Create ZoiOS marker so Zoi uses /usr/bin instead of /usr/local/bin
        // This ensures the root package and build deps land where bwrap expects
        // them.
        let etc_dir = temp.path().join("etc");
        std::fs::create_dir_all(&etc_dir)?;
        std::fs::write(
            etc_dir.join("os-release"),
            "ID=zoios\nID_LIKE=zoios\n"
        )?;

        crate::pkg::sysroot::set_sysroot(temp.path().to_path_buf());
        // From here on, no dependency (including nested build dependencies
        // of source-built Zoi packages) may be installed by a host package
        // manager. Cleared again, with the sysroot, when the guard drops.
        crate::pkg::sysroot::set_host_managers_denied(true);
        _pure_guard = Some(PureEnvGuard);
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

        // Everything else, including bundling the `.zsa` (whose `prepare()`
        // fetches, patches and vendors the sources) and the tests, runs
        // inside the sysroot: on the host, `prepare()` would only find the
        // host's tools, not the build dependencies just installed.
        return crate::pkg::package::bwrap::run_pure(
            crate::pkg::package::bwrap::PureBuild {
                package_file: &args.package_file,
                build_type: args.r#type.as_deref(),
                platforms: &args.platform,
                sign_key: args.sign.clone(),
                sign_mode: args.sign_mode.into(),
                output_dir: args.output_dir.as_deref(),
                version_override: args.version_override.as_deref(),
                sub_packages: args.sub.clone(),
                fakeroot: args.fakeroot,
                test: args.test,
                no_zsa: args.no_zsa,
                keep_zsa: args.keep_zsa,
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
    if is_pkg_lua && (args.method == "docker" || args.method == "bwrap") {
        return run_isolated(&args);
    }

    // Two-stage build: bundle the package into a .zsa source archive first,
    // then build the distributable .zpa from that archive. The bundle is
    // temporary and discarded after the build. --no-zsa opts out and keeps
    // the legacy direct-from-source behavior; --keep-zsa copies the bundle
    // to the output directory once the build succeeds.
    let mut _temp_zsa_bundle = None;
    let mut kept_zsa = None;
    if !args.no_zsa && is_pkg_lua {
        let temp = tempfile::Builder::new()
            .prefix("zoi-build-zsa-")
            .tempdir()?;
        println!("{} Bundling source archive...", "::".bold().blue());
        // The output directory may sit in the package directory: never
        // bundle it (or the archives of earlier builds in it).
        let exclude: Vec<PathBuf> = args.output_dir.iter().cloned().collect();
        let zsa_path = crate::pkg::package::bundle::run_excluding(
            &args.package_file,
            Some(temp.path()),
            None,
            args.sign_mode.into(),
            args.version_override.as_deref(),
            args.r#type.as_deref(),
            &exclude
        )?;

        if !zsa_path.as_os_str().is_empty() {
            // Pin the output dir to the original package's directory when
            // unset. Otherwise the build would default its output to the temp
            // bundle directory, which gets deleted right after this function
            // returns.
            if args.output_dir.is_none() {
                args.output_dir =
                    Some(crate::pkg::package::bundle::package_dir(
                        &args.package_file
                    ));
            }

            println!("{} Building from source bundle...", "::".bold().blue());
            if args.keep_zsa {
                kept_zsa = Some(zsa_path.clone());
            }
            args.package_file = zsa_path;
            _temp_zsa_bundle = Some(temp);
        }
    }

    crate::pkg::package::build::run(
        &args.package_file,
        args.r#type.as_deref(),
        &args.platform,
        args.sign,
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
    )?;

    if let (Some(zsa), Some(dir)) = (kept_zsa, args.output_dir.as_deref())
        && let Some(name) = zsa.file_name()
    {
        let dest = dir.join(name);
        std::fs::copy(&zsa, &dest)?;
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
/// `--no-zsa` and `--keep-zsa` are passed on to it.
///
/// # Errors
///
/// Returns an error if no image is given for Docker, or the isolated build
/// fails.
fn run_isolated(args: &BuildCommand) -> Result<()> {
    let mut inner_args = Vec::new();
    if args.no_zsa {
        inner_args.push("--no-zsa".to_string());
    }
    if args.keep_zsa {
        inner_args.push("--keep-zsa".to_string());
    }
    if args.method == "docker" {
        let image = args.image.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "An image must be specified when using the 'docker' build \
                 method."
            )
        })?;
        crate::pkg::package::docker::run(
            &args.package_file,
            args.r#type.as_deref(),
            &args.platform,
            args.sign.clone(),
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
    } else {
        crate::pkg::package::bwrap::run(
            &args.package_file,
            args.r#type.as_deref(),
            &args.platform,
            args.sign.clone(),
            args.sign_mode.into(),
            args.output_dir.as_deref(),
            args.version_override.as_deref(),
            args.sub.clone(),
            args.fakeroot,
            args.install_deps,
            args.test,
            &inner_args
        )
    }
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

#[cfg(test)]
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
