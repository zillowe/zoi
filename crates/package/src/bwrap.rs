//! Linux isolation using Bubblewrap.
//!
//! This module provides a way to run Zoi package builds inside a
//! Bubblewrap (`bwrap`) sandbox on Linux. This ensures that the build
//! process is isolated from the host system and has restricted access
//! to the filesystem and network.

#[cfg(target_os = "linux")]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use zoi_lua::api::lifecycle::{LUA_UTILS_DIR, required_lua_util_names};

#[cfg(any(target_os = "linux", test))]
use super::isolated::CONTAINER_OUTPUT_DIR;
#[cfg(target_os = "linux")]
use super::isolated::IsolatedOutput;

/// Where a sandboxed build sees the recipe's directory, unless it belongs
/// to a registry ([`REGISTRY_DIR`]).
const WORKDIR: &str = "/work";

/// Where a sandboxed build sees the recipe's registry: its `repo.yaml` (for
/// the registry's build flags) and, when the recipe loads shared modules
/// from it with `REQUIRE`, its `lua-utils`, with the recipe's directory
/// under it as `recipe`.
const REGISTRY_DIR: &str = "/zoi-registry";

/// How a sandboxed build sees the recipe's directory, and what is bound in
/// for it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WorkLayout {
    /// The recipe's directory inside the sandbox.
    pub(crate) workdir: PathBuf,
    /// Bound writable: the recipe's directory, at `workdir`.
    pub(crate) rw: Vec<(PathBuf, PathBuf)>,
    /// Bound read-only: the registry's `repo.yaml`, and its `lua-utils`
    /// when the recipe needs them.
    pub(crate) ro: Vec<(PathBuf, PathBuf)>
}

/// The sandbox layout for the recipe `package_file` in `package_dir`.
///
/// The build reads its registry's `build_flags` from the `repo.yaml` above
/// the recipe, and `REQUIRE` finds modules in `lua-utils` next to the recipe
/// or at the root of its registry. The recipe's directory alone (at
/// [`WORKDIR`]) has neither of the registry's: a recipe in a registry gets
/// its `repo.yaml` (and, when it loads modules and has none of its own, its
/// `lua-utils`) read-only at [`REGISTRY_DIR`], with its directory below
/// them, so they resolve as on the host. A `.zsa` bundle carries both
/// itself.
pub(crate) fn work_layout(
    package_file: &Path,
    package_dir: &Path
) -> WorkLayout {
    let Some(root) = package_dir
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("repo.yaml").is_file())
    else {
        return WorkLayout {
            workdir: PathBuf::from(WORKDIR),
            rw: vec![(package_dir.to_path_buf(), PathBuf::from(WORKDIR))],
            ro: Vec::new()
        };
    };

    let loads_modules = package_file
        .to_str()
        .is_some_and(|name| name.ends_with(".pkg.lua"))
        && std::fs::read_to_string(package_file)
            .is_ok_and(|code| !required_lua_util_names(&code).is_empty());
    let shares_modules = loads_modules
        && !package_dir.join(LUA_UTILS_DIR).exists()
        && root.join(LUA_UTILS_DIR).is_dir();

    let registry = PathBuf::from(REGISTRY_DIR);
    let workdir = registry.join("recipe");
    let mut ro = vec![(root.join("repo.yaml"), registry.join("repo.yaml"))];
    if shares_modules {
        ro.push((root.join(LUA_UTILS_DIR), registry.join(LUA_UTILS_DIR)));
    }
    WorkLayout {
        rw: vec![(package_dir.to_path_buf(), workdir.clone())],
        ro,
        workdir
    }
}

/// Where an offline build finds the source bundle it builds from.
#[cfg(any(target_os = "linux", test))]
const BUNDLE_DIR: &str = "/bundle";

/// Options of a build in a sandbox ([`run`] and [`run_pure`]).
pub struct SandboxedBuild<'a> {
    /// The `.pkg.lua` (or `.zsa`) file to build.
    pub package_file: &'a Path,
    /// The build type (e.g. `source`).
    pub build_type: Option<&'a str>,
    /// The platforms to build for.
    pub platforms: &'a [String],
    /// The key to sign the produced archives with, on the host.
    pub sign_key: Option<&'a str>,
    /// How to attach the signatures.
    pub sign_mode: zoi_core::types::SignMode,
    /// Where to write the archives (defaults to the package's directory).
    pub output_dir: Option<&'a Path>,
    /// Overrides the package version.
    pub version_override: Option<&'a str>,
    /// The sub-packages to build.
    pub sub_packages: Option<Vec<String>>,
    /// Force root ownership in the built archives.
    pub fakeroot: bool,
    /// Install the build dependencies inside the sandbox. Not for an offline
    /// build, which has them installed before.
    pub install_deps: bool,
    /// Run the package's tests on what it staged.
    pub test: bool,
    /// Build directly from the `.pkg.lua`, without a `.zsa` bundle.
    pub no_zsa: bool,
    /// Keep the `.zsa` bundle in the output directory.
    pub keep_zsa: bool,
    /// Whether this is one of several builds of the package for different
    /// platforms: a kept bundle then has its platform in its name.
    pub several: bool,
    /// Fetch the sources and run `prepare()` first, then build from the
    /// bundle of them in a second sandbox that has no network.
    pub offline: bool,
    /// Secrets the build may read: their names in [`SECRETS_DIR`] and their
    /// files on the host.
    pub secrets: &'a [(String, PathBuf)]
}

/// Where a `--pure` build finds the secrets it was given: in the sandbox's
/// own `/run`, so they are never part of the sysroot or an archive.
pub const SECRETS_DIR: &str = "/run/zoi-secrets";

/// Runs the package build process inside a Bubblewrap sandbox.
///
/// The sandbox runs `zoi package build --method native` on the package.
/// Given a `.pkg.lua`, that inner build bundles the `.zsa` itself, so
/// `prepare()` runs inside the sandbox, never on the host.
///
/// # Errors
///
/// Returns an error if:
/// - Not running on Linux.
/// - Bubblewrap is not installed.
/// - The build process fails inside the sandbox.
pub fn run(opts: &SandboxedBuild<'_>) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = opts;
        Err(anyhow!("Bubblewrap ('bwrap') is only supported on Linux."))
    }

    #[cfg(target_os = "linux")]
    {
        use colored::Colorize;

        println!(
            "{} Building package using Bubblewrap sandbox...",
            "::".bold().blue()
        );
        if !zoi_core::utils::command_exists("bwrap") {
            return Err(anyhow!(
                "Bubblewrap ('bwrap') is not installed or not in PATH. Please \
                 install it to use this method."
            ));
        }
        build(opts, zoi_core::sysroot::get_sysroot())
    }
}

/// Runs a whole `--pure` build inside the sysroot: bundling the source
/// archive (which runs `prepare()`, so fetching, patching and vendoring) as
/// well as building and packaging. Nothing of the package runs on the host,
/// so it only sees the sysroot's packages, never the host's tools.
///
/// The sysroot must already be set up (`zoi_core::sysroot::set_sysroot`)
/// with the root package and the build dependencies installed.
///
/// # Errors
///
/// Returns an error if:
/// - Not running on Linux, or no sysroot is set.
/// - The build fails inside the sandbox.
/// - Signing the produced archives fails.
pub fn run_pure(opts: &SandboxedBuild<'_>) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = opts;
        Err(anyhow!("Bubblewrap ('bwrap') is only supported on Linux."))
    }

    #[cfg(target_os = "linux")]
    {
        use colored::Colorize;

        let root = zoi_core::sysroot::get_sysroot().ok_or_else(|| {
            anyhow!("A --pure build needs its sysroot to be set up first.")
        })?;
        println!(
            "{} Bundling and building inside the pure sysroot...",
            "::".bold().blue()
        );
        build(opts, Some(root))
    }
}

/// The error for a build in `sandbox` that ended with `status`: its exit
/// code, or the signal that killed it (as when the memory ran out).
pub(crate) fn build_failed(
    sandbox: &str,
    status: std::process::ExitStatus
) -> anyhow::Error {
    anyhow!("{sandbox} build failed ({status})")
}

/// Builds as `opts` says, in the sysroot `root` or else with the host's
/// programs, and signs and delivers the archives.
#[cfg(target_os = "linux")]
fn build(opts: &SandboxedBuild<'_>, root: Option<PathBuf>) -> Result<()> {
    use colored::Colorize;

    let package_file = opts.package_file.canonicalize()?;
    let package_dir = package_file.parent().ok_or_else(|| {
        anyhow!("Could not get parent directory of package file")
    })?;
    let output_dir = if let Some(dir) = opts.output_dir {
        std::fs::create_dir_all(dir)?;
        dir.canonicalize()?
    } else {
        package_dir.to_path_buf()
    };
    let current = zoi_core::utils::get_platform()?;

    // Signing never happens inside the sandbox: the build runs untrusted
    // package code, so the keys and passphrases stay on the host and the
    // produced archives are signed after the sandbox exits.
    let output = IsolatedOutput::prepare(
        &package_file,
        opts.platforms,
        &current,
        opts.version_override,
        &output_dir
    )?;
    let sandbox = Sandbox {
        root,
        home: zoi_core::utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not get home directory"))?,
        zoi_exe: std::env::current_exe()?,
        fakeroot: opts.fakeroot,
        sign_key: opts.sign_key
    };
    let layout = work_layout(&package_file, package_dir);
    let file_name = package_file
        .file_name()
        .ok_or_else(|| anyhow!("Invalid package file name"))?;
    // An absolute path: a sysroot sandbox starts in `/`, not in the package
    // directory, so a bare file name would not be found there.
    let recipe = layout.workdir.join(file_name).display().to_string();
    let mut ro = layout.ro.clone();
    ro.extend(secret_binds(opts.secrets));

    let is_bundle = package_file.extension().is_some_and(|ext| ext == "zsa");
    if opts.offline && !is_bundle {
        let platforms = super::build::platforms_to_build(
            &package_file,
            opts.platforms,
            &current,
            opts.version_override
        )?;
        for platform in &platforms {
            let fetch = Stage {
                args: bundle_command_args(&recipe, platform, opts),
                workdir: layout.workdir.clone(),
                rw: layout.rw.clone(),
                ro: ro.clone(),
                network: true
            };
            build_offline(
                &sandbox,
                opts,
                platform,
                platforms.len() > 1 || opts.several,
                fetch,
                &output
            )?;
        }
    } else {
        // The inner build is the plain two-stage `zoi package build`: given
        // the `.pkg.lua`, it bundles the `.zsa` itself, inside the sandbox.
        let mut args = build_command_args(recipe, opts, opts.platforms);
        if opts.no_zsa {
            args.push("--no-zsa".to_string());
        }
        if opts.keep_zsa {
            args.push("--keep-zsa".to_string());
        }
        let mut rw = layout.rw.clone();
        rw.push(output_bind(&output));
        sandbox.run(&Stage {
            args,
            workdir: layout.workdir.clone(),
            rw,
            ro,
            network: !opts.offline
        })?;
        // The build inside knows of its own platform only.
        if opts.several
            && let [platform] = opts.platforms
        {
            name_bundles_after(output.path(), platform)?;
        }
    }

    println!("{}", "Bubblewrap build successful!".green());
    output.deliver(opts.sign_key, opts.sign_mode)
}

/// Builds the package for `platform` without a network: `fetch` bundles the
/// sources, with one, and a second sandbox builds from that bundle.
///
/// With `--keep-zsa` the bundle goes to `output` too, with the platform in
/// its name when there are `several`.
#[cfg(target_os = "linux")]
fn build_offline(
    sandbox: &Sandbox<'_>,
    opts: &SandboxedBuild<'_>,
    platform: &str,
    several: bool,
    mut fetch: Stage,
    output: &IsolatedOutput
) -> Result<()> {
    use colored::Colorize;

    let bundles = super::scratch::ScratchDir::create_on_disk("zoi-bundle-")?;
    println!(
        "{} Fetching the sources for {platform}...",
        "::".bold().blue()
    );
    fetch
        .rw
        .push((bundles.path().to_path_buf(), PathBuf::from(BUNDLE_DIR)));
    sandbox.run(&fetch)?;
    let name = only_bundle(bundles.path())?;

    println!(
        "{} Building for {platform} without a network...",
        "::".bold().blue()
    );
    // The recipe's directory is not there: what the build needs of it is in
    // the bundle.
    let mut ro =
        vec![(bundles.path().to_path_buf(), PathBuf::from(BUNDLE_DIR))];
    ro.extend(secret_binds(opts.secrets));
    sandbox
        .run(&Stage {
            args: build_command_args(
                format!("{BUNDLE_DIR}/{name}"),
                opts,
                &[platform.to_string()]
            ),
            workdir: PathBuf::from(BUNDLE_DIR),
            rw: vec![output_bind(output)],
            ro,
            network: false
        })
        .map_err(|e| {
            anyhow!(
                "{e}\nbuild(), package() and test() had no network \
                 (--offline-build). If one of them downloads something, do \
                 that in prepare() or with `sources`, or set `build_network = \
                 true` in the recipe."
            )
        })?;

    if opts.keep_zsa {
        let kept = match name.strip_suffix(".zsa") {
            Some(stem) if several => format!("{stem}-{platform}.zsa"),
            _ => name.clone()
        };
        std::fs::copy(bundles.path().join(&name), output.path().join(kept))?;
    }
    Ok(())
}

/// Puts `platform` in the names of the source bundles in `dir`.
///
/// # Errors
///
/// Returns an error if one cannot be renamed.
#[cfg(any(target_os = "linux", test))]
fn name_bundles_after(dir: &Path, platform: &str) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ending| ending == "zsa")
            && let Some(stem) = path.file_stem()
        {
            let mut name = stem.to_os_string();
            name.push(format!("-{platform}.zsa"));
            std::fs::rename(&path, path.with_file_name(name))?;
        }
    }
    Ok(())
}

/// The name of the source bundle in `dir`, where `zoi package bundle` wrote
/// it.
///
/// # Errors
///
/// Returns an error if there is none, or anything else: the package's code
/// ran in that sandbox.
#[cfg(target_os = "linux")]
fn only_bundle(dir: &Path) -> Result<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_bundle =
            Path::new(&name).extension().is_some_and(|e| e == "zsa");
        if !entry.file_type()?.is_file() || !is_bundle {
            return Err(anyhow!(
                "'{name}' was written beside the source bundle. Nothing was \
                 kept."
            ));
        }
        names.push(name);
    }
    match names.as_slice() {
        [name] => Ok(name.clone()),
        [] => Err(anyhow!(
            "The package has no source bundle (`zsa = false`), so its sources \
             cannot be fetched before an --offline-build. Build it without, \
             or set `build_network = true` in the recipe."
        )),
        _ => Err(anyhow!("More than one source bundle was written"))
    }
}

/// How `output` is bound into a sandbox.
#[cfg(target_os = "linux")]
fn output_bind(output: &IsolatedOutput) -> (PathBuf, PathBuf) {
    (
        output.path().to_path_buf(),
        PathBuf::from(CONTAINER_OUTPUT_DIR)
    )
}

/// How `secrets` are bound into a sandbox, read-only.
#[cfg(target_os = "linux")]
fn secret_binds(
    secrets: &[(String, PathBuf)]
) -> impl Iterator<Item = (PathBuf, PathBuf)> + '_ {
    secrets
        .iter()
        .map(|(name, file)| (file.clone(), Path::new(SECRETS_DIR).join(name)))
}

/// What a Zoi inside a sandbox does, and what it sees for it.
#[cfg(target_os = "linux")]
struct Stage {
    /// Its arguments.
    args: Vec<String>,
    /// The directory it starts in (with the host's programs; in a sysroot it
    /// is `/`).
    workdir: PathBuf,
    /// Bound writable: paths on the host and in the sandbox.
    rw: Vec<(PathBuf, PathBuf)>,
    /// Bound read-only, likewise.
    ro: Vec<(PathBuf, PathBuf)>,
    /// Whether it has the host's network, or only a loopback device.
    network: bool
}

/// The sandbox of a build, the same for each of its stages.
#[cfg(target_os = "linux")]
struct Sandbox<'a> {
    /// The sysroot it runs in. `None` for the host's programs.
    root: Option<PathBuf>,
    /// The user's home directory.
    home: PathBuf,
    /// The Zoi that runs inside.
    zoi_exe: PathBuf,
    /// Whether it looks like root inside.
    fakeroot: bool,
    /// The keys the archives are signed with afterwards (`--sign`), which
    /// may name variables the build must not see.
    sign_key: Option<&'a str>
}

#[cfg(target_os = "linux")]
impl Sandbox<'_> {
    /// Runs one stage.
    ///
    /// # Errors
    ///
    /// Returns an error if the sandbox cannot be started, or what it ran
    /// failed.
    fn run(&self, stage: &Stage) -> Result<()> {
        let mut command = match &self.root {
            Some(root) => self.command_in_sysroot(root, stage)?,
            None => self.command_on_host(stage)?
        };
        let status = zoi_core::screen::status(&mut command)?;
        if status.success() {
            return Ok(());
        }
        Err(build_failed("Bubblewrap", status))
    }

    /// The command that runs `stage` inside the sysroot `root`.
    ///
    /// The Zoi binary is bound read-only as `/zoi_bin/zoi`, alone: its
    /// directory (`/usr/bin` on most hosts) would put every host tool in
    /// front of the sysroot's on `PATH`, and a writable bind would let the
    /// build change them.
    fn command_in_sysroot(
        &self,
        root: &Path,
        stage: &Stage
    ) -> Result<std::process::Command> {
        use colored::Colorize;

        println!(
            "{} Isolated build using sysroot: {}",
            "::".bold().yellow(),
            root.display()
        );

        let mut envs = std::collections::HashMap::new();
        envs.insert(
            "PATH".to_string(),
            "/zoi_bin:/usr/bin:/bin:/usr/sbin:/sbin".to_string()
        );
        envs.insert("ZOI_SKIP_LOCK".to_string(), "1".to_string());
        envs.insert("HOME".to_string(), self.home.display().to_string());
        // Nothing else of the environment gets in, but this repeats a build.
        if let Some(date) = super::source_date::from_environment()? {
            envs.insert(
                super::source_date::VARIABLE.to_string(),
                date.to_string()
            );
        }

        let mut ro =
            vec![(self.zoi_exe.clone(), PathBuf::from("/zoi_bin/zoi"))];
        ro.extend_from_slice(&stage.ro);
        zoi_sandbox::wrap_build_command_in_root(
            root,
            Path::new("/zoi_bin/zoi"),
            &stage.args,
            &envs,
            &stage.rw,
            &ro,
            self.fakeroot,
            stage.network
        )
    }

    /// The command that runs `stage` with the host's programs, read-only.
    fn command_on_host(&self, stage: &Stage) -> Result<std::process::Command> {
        let zoi_exe_dir = self
            .zoi_exe
            .parent()
            .ok_or_else(|| anyhow!("Could not get zoi executable directory"))?;
        let workdir = stage.workdir.display().to_string();
        let mut args: Vec<String> = Vec::new();
        let mut add = |values: &[&str]| {
            args.extend(values.iter().map(|value| (*value).to_string()));
        };

        add(&["--unshare-all"]);
        if stage.network {
            add(&["--share-net"]);
        }
        add(&["--new-session", "--die-with-parent"]);
        add(&["--hostname", "zoi-build"]);
        add(&["--dev", "/dev", "--proc", "/proc"]);
        add(&["--tmpfs", "/tmp", "--tmpfs", "/run", "--tmpfs", "/var"]);
        add(&["--ro-bind", "/usr", "/usr"]);
        add(&["--symlink", "/usr/bin", "/bin"]);
        add(&["--symlink", "/usr/lib", "/lib"]);
        add(&["--symlink", "/usr/lib64", "/lib64"]);
        add(&["--symlink", "/usr/sbin", "/sbin"]);
        add(&["--ro-bind", "/etc", "/etc"]);
        add(&["--ro-bind", &zoi_exe_dir.display().to_string(), "/zoi_bin"]);
        add(&["--chdir", &workdir]);
        add(&["--setenv", "PATH", "/zoi_bin:/usr/bin:/bin:/usr/sbin:/sbin"]);
        add(&["--setenv", "ZOI_SKIP_LOCK", "1"]);

        for (option, binds) in [("--bind", &stage.rw), ("--ro-bind", &stage.ro)]
        {
            for (host, guest) in binds {
                add(&[
                    option,
                    &host.display().to_string(),
                    &guest.display().to_string()
                ]);
            }
        }

        // Zoi's data directories are exposed read-only: the inner
        // `zoi package build --method native` only reads registry metadata
        // and keys from them, and package build scripts must not be able to
        // tamper with the store, databases, trust stores or keyrings on the
        // host.
        for data in [
            zoi_core::utils::get_user_data_dir()?,
            PathBuf::from("/var/lib/zoi")
        ] {
            if data.exists() {
                let data = data.display().to_string();
                add(&["--ro-bind", &data, &data]);
            }
        }

        let (uid, gid) = if self.fakeroot {
            (0, 0)
        } else {
            (
                nix::unistd::getuid().as_raw(),
                nix::unistd::getgid().as_raw()
            )
        };
        add(&["--uid", &uid.to_string(), "--gid", &gid.to_string()]);
        add(&["--setenv", "HOME", &self.home.display().to_string()]);
        add(&["/zoi_bin/zoi"]);
        args.extend_from_slice(&stage.args);

        // The build sees the host's variables (`CFLAGS`, a proxy), but none
        // that hold a secret. They must not even be in bwrap's own
        // environment, which the build can read in `/proc/1/environ`.
        let mut command = zoi_sandbox::bwrap_command();
        command
            .envs(build_environment(std::env::vars_os(), self.sign_key))
            .args(args);
        Ok(command)
    }
}

/// The variables of `environment` a `--method bwrap` build may see: all but
/// those named like a secret, and those `sign_key` (`--sign`) reads a key or
/// passphrase from, whatever their names.
#[cfg(target_os = "linux")]
fn build_environment(
    environment: impl Iterator<Item = (OsString, OsString)>,
    sign_key: Option<&str>
) -> Vec<(OsString, OsString)> {
    let mut signing = Vec::new();
    for entry in sign_key.unwrap_or_default().split(',').map(str::trim) {
        let (key, password) = match entry.rsplit_once('#') {
            Some((key, password)) => (key, Some(password)),
            None => (entry, None)
        };
        signing.extend(password);
        signing.extend(key.strip_prefix("env:"));
    }
    environment
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            !signing.contains(&name.as_ref())
                && !zoi_sandbox::is_sensitive_env_var(&name)
                && !zoi_core::utils::is_secret_env_name(&name)
        })
        .collect()
}

/// The arguments of the Zoi that builds `package_file` for `platforms`
/// inside the sandbox.
///
/// Signing options are intentionally not forwarded: archives are signed on the
/// host after the sandbox exits.
#[cfg(any(target_os = "linux", test))]
fn build_command_args(
    package_file: String,
    opts: &SandboxedBuild<'_>,
    platforms: &[String]
) -> Vec<String> {
    let mut args = vec![
        "package".to_string(),
        "build".to_string(),
        package_file,
        "--output-dir".to_string(),
        CONTAINER_OUTPUT_DIR.to_string(),
        "--method".to_string(),
        "native".to_string(),
    ];

    if let Some(build_type) = opts.build_type {
        args.extend(["--type".to_string(), build_type.to_string()]);
    }
    for platform in platforms {
        args.extend(["--platform".to_string(), platform.clone()]);
    }
    if let Some(version_override) = opts.version_override {
        args.extend([
            "--version-override".to_string(),
            version_override.to_string()
        ]);
    }
    for sub_package in opts.sub_packages.iter().flatten() {
        args.extend(["--sub".to_string(), sub_package.clone()]);
    }
    if opts.fakeroot {
        args.push("--fakeroot".to_string());
    }
    if opts.install_deps && !opts.offline {
        args.push("--install-deps".to_string());
    }
    if opts.test {
        args.push("--test".to_string());
    }
    if opts.offline {
        // Downloads of Zoi's own functions then fail with a clear message.
        args.push("--offline".to_string());
    }

    args
}

/// The arguments of the Zoi that fetches the sources of `package_file` for
/// `platform`, before an offline build.
#[cfg(any(target_os = "linux", test))]
fn bundle_command_args(
    package_file: &str,
    platform: &str,
    opts: &SandboxedBuild<'_>
) -> Vec<String> {
    let mut args: Vec<String> = [
        "package",
        "bundle",
        package_file,
        "--output-dir",
        BUNDLE_DIR,
        "--platform",
        platform
    ]
    .map(str::to_string)
    .to_vec();
    if let Some(build_type) = opts.build_type {
        args.extend(["--build-type".to_string(), build_type.to_string()]);
    }
    if let Some(version_override) = opts.version_override {
        args.extend([
            "--version-override".to_string(),
            version_override.to_string()
        ]);
    }
    args
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{
        SandboxedBuild, WorkLayout, build_command_args, bundle_command_args,
        work_layout
    };

    /// A registry with `lua-utils/sh.lua` and the recipe
    /// `core/demo/demo.pkg.lua` holding `code`; returns the recipe's path.
    fn registry(root: &Path, code: &str) -> PathBuf {
        let dir = root.join("core/demo");
        fs::create_dir_all(&dir).expect("recipe directory");
        fs::create_dir_all(root.join("lua-utils")).expect("lua-utils");
        fs::write(root.join("repo.yaml"), "name: demo\n").expect("repo.yaml");
        fs::write(root.join("lua-utils/sh.lua"), "return {}\n")
            .expect("sh.lua");
        let recipe = dir.join("demo.pkg.lua");
        fs::write(&recipe, code).expect("recipe");
        recipe
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_build_says_how_it_ended() {
        use std::os::unix::process::ExitStatusExt;

        for (raw, text) in [
            (1 << 8, "Docker build failed (exit status: 1)"),
            (9, "Docker build failed (signal: 9 (SIGKILL))")
        ] {
            let status = std::process::ExitStatus::from_raw(raw);
            let error = super::build_failed("Docker", status);
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn kept_bundles_are_named_after_their_platform() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["demo-1.0-1.zsa", "demo-1.0-1-linux-amd64.zpa"] {
            std::fs::write(dir.path().join(name), "").expect("file");
        }
        super::name_bundles_after(dir.path(), "linux-amd64").expect("named");
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["demo-1.0-1-linux-amd64.zpa", "demo-1.0-1-linux-amd64.zsa"]
        );
    }

    #[test]
    fn recipes_loading_modules_see_their_registry() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let recipe = registry(&root, "local sh = REQUIRE(\"sh\")\n");
        let dir = root.join("core/demo");
        assert_eq!(
            work_layout(&recipe, &dir),
            WorkLayout {
                workdir: PathBuf::from("/zoi-registry/recipe"),
                rw: vec![(dir.clone(), PathBuf::from("/zoi-registry/recipe"))],
                ro: vec![
                    (
                        root.join("repo.yaml"),
                        PathBuf::from("/zoi-registry/repo.yaml")
                    ),
                    (
                        root.join("lua-utils"),
                        PathBuf::from("/zoi-registry/lua-utils")
                    ),
                ]
            }
        );
    }

    #[test]
    fn other_recipes_see_only_their_registry_manifest() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let dir = root.join("core/demo");
        let manifest_only = WorkLayout {
            workdir: PathBuf::from("/zoi-registry/recipe"),
            rw: vec![(dir.clone(), PathBuf::from("/zoi-registry/recipe"))],
            ro: vec![(
                root.join("repo.yaml"),
                PathBuf::from("/zoi-registry/repo.yaml")
            )]
        };

        // No REQUIRE.
        let recipe = registry(&root, "metadata({ name = \"demo\" })\n");
        assert_eq!(work_layout(&recipe, &dir), manifest_only);

        // Its own lua-utils, which REQUIRE finds first.
        let recipe = registry(&root, "local sh = REQUIRE(\"sh\")\n");
        fs::create_dir_all(dir.join("lua-utils")).expect("own lua-utils");
        assert_eq!(work_layout(&recipe, &dir), manifest_only);
    }

    #[test]
    fn recipes_outside_a_registry_keep_the_plain_work_directory() {
        let temp = tempfile::tempdir().expect("temp dir");
        let dir = temp.path().canonicalize().expect("canonical temp dir");
        let recipe = dir.join("demo.pkg.lua");
        fs::write(&recipe, "local sh = REQUIRE(\"sh\")\n").expect("recipe");
        assert_eq!(
            work_layout(&recipe, &dir),
            WorkLayout {
                workdir: PathBuf::from("/work"),
                rw: vec![(dir.clone(), PathBuf::from("/work"))],
                ro: Vec::new()
            }
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_sandboxed_build_gets_no_secrets_in_its_environment() {
        let environment = [
            "CFLAGS",
            "http_proxy",
            "PATH",
            "ZOI_SIGNING_PASSWORD",
            "GPG_PRIVATE_KEY",
            "CI_JOB_TOKEN",
            "CI_REPOSITORY_URL",
            "SSH_AUTH_SOCK",
            "MY_CERT",
            "UNLOCK"
        ]
        .into_iter()
        .map(|name| (name.into(), "value".into()));
        let kept: Vec<String> = super::build_environment(
            environment,
            Some("old.asc, env:MY_CERT#UNLOCK")
        )
        .into_iter()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
        assert_eq!(kept, ["CFLAGS", "http_proxy", "PATH"]);
    }

    /// A build of `demo.pkg.lua` with `platforms` and the defaults.
    fn options(platforms: &[String]) -> SandboxedBuild<'_> {
        SandboxedBuild {
            package_file: Path::new("demo.pkg.lua"),
            build_type: None,
            platforms,
            sign_key: Some("key.asc"),
            sign_mode: zoi_core::types::SignMode::Embed,
            output_dir: None,
            version_override: None,
            sub_packages: None,
            fakeroot: false,
            install_deps: false,
            test: false,
            no_zsa: false,
            keep_zsa: false,
            several: false,
            offline: false,
            secrets: &[]
        }
    }

    #[test]
    fn build_arguments_keep_shell_syntax_as_data() {
        let platforms = ["linux-amd64; id".to_string()];
        let opts = SandboxedBuild {
            build_type: Some("source; id"),
            version_override: Some("1.0.0; id"),
            sub_packages: Some(vec!["sub; id".to_string()]),
            fakeroot: true,
            install_deps: true,
            test: true,
            ..options(&platforms)
        };
        let args = build_command_args(
            "package; touch /tmp/pwned.pkg.lua".to_string(),
            &opts,
            &platforms
        );

        for expected in [
            "package; touch /tmp/pwned.pkg.lua",
            "source; id",
            "linux-amd64; id",
            "1.0.0; id",
            "sub; id",
            "--install-deps"
        ] {
            assert!(args.iter().any(|a| a == expected), "{expected}");
        }
        assert!(!args.iter().any(|a| a == "--sign" || a == "--sign-mode"));
    }

    #[test]
    fn an_offline_build_is_told_so_and_installs_nothing() {
        let platforms = ["linux-amd64".to_string()];
        let opts = SandboxedBuild {
            build_type: Some("source"),
            version_override: Some("2.0.0"),
            install_deps: true,
            offline: true,
            ..options(&platforms)
        };
        let args = build_command_args(
            "/bundle/demo.zsa".to_string(),
            &opts,
            &platforms
        );
        assert!(args.iter().any(|a| a == "--offline"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--install-deps"), "{args:?}");

        // Fetched as it is built.
        assert_eq!(
            bundle_command_args("/work/demo.pkg.lua", "linux-amd64", &opts),
            [
                "package",
                "bundle",
                "/work/demo.pkg.lua",
                "--output-dir",
                "/bundle",
                "--platform",
                "linux-amd64",
                "--build-type",
                "source",
                "--version-override",
                "2.0.0"
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_the_stage_that_fetches_has_a_network() {
        let sandbox = super::Sandbox {
            root: None,
            home: PathBuf::from("/home/demo"),
            zoi_exe: PathBuf::from("/usr/bin/zoi"),
            fakeroot: false,
            sign_key: None
        };
        for network in [true, false] {
            let command = sandbox
                .command_on_host(&super::Stage {
                    args: vec!["package".to_string()],
                    workdir: PathBuf::from("/work"),
                    rw: Vec::new(),
                    ro: Vec::new(),
                    network
                })
                .expect("command");
            let has = |flag: &str| command.get_args().any(|arg| arg == flag);
            assert!(has("--unshare-all"));
            assert_eq!(has("--share-net"), network);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_fetching_stage_may_only_leave_a_bundle() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(super::only_bundle(dir.path()).is_err());
        fs::write(dir.path().join("demo-1.0.0-1.zsa"), "").expect("bundle");
        assert_eq!(
            super::only_bundle(dir.path()).expect("the bundle"),
            "demo-1.0.0-1.zsa"
        );
        fs::write(dir.path().join("notes.txt"), "").expect("planted file");
        assert!(super::only_bundle(dir.path()).is_err());
    }
}
