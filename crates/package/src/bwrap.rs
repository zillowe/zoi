//! Linux isolation using Bubblewrap.
//!
//! This module provides a way to run Zoi package builds inside a
//! Bubblewrap (`bwrap`) sandbox on Linux. This ensures that the build
//! process is isolated from the host system and has restricted access
//! to the filesystem and network.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use zoi_lua::api::lifecycle::{LUA_UTILS_DIR, required_lua_util_names};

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

/// Runs the package build process inside a Bubblewrap sandbox.
///
/// The sandbox runs `zoi package build --method native` on the package;
/// `inner_args` (such as `--no-zsa` or `--keep-zsa`) are passed on to it.
/// Given a `.pkg.lua`, that inner build bundles the `.zsa` itself, so
/// `prepare()` runs inside the sandbox, never on the host.
///
/// # Errors
///
/// Returns an error if:
/// - Not running on Linux.
/// - Bubblewrap is not installed.
/// - The build process fails inside the sandbox.
pub fn run(
    package_file: &Path,
    build_type: Option<&str>,
    platforms: &[String],
    sign_key: Option<String>,
    sign_mode: zoi_core::types::SignMode,
    output_dir: Option<&Path>,
    version_override: Option<&str>,
    sub_packages: Option<Vec<String>>,
    fakeroot: bool,
    install_deps: bool,
    test: bool,
    inner_args: &[String]
) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (
            package_file,
            build_type,
            platforms,
            sign_key,
            sign_mode,
            output_dir,
            version_override,
            sub_packages,
            fakeroot,
            install_deps,
            test,
            inner_args
        );
        return Err(anyhow!(
            "Bubblewrap ('bwrap') is only supported on Linux."
        ));
    }

    #[cfg(target_os = "linux")]
    {
        use std::process::Command;

        use colored::Colorize;
        use zoi_core::utils;

        println!(
            "{} Building package using Bubblewrap sandbox...",
            "::".bold().blue()
        );

        if !utils::command_exists("bwrap") {
            return Err(anyhow!(
                "Bubblewrap ('bwrap') is not installed or not in PATH. Please \
                 install it to use this method."
            ));
        }

        let abs_package_file = package_file.canonicalize()?;
        let package_dir = abs_package_file.parent().ok_or_else(|| {
            anyhow!("Could not get parent directory of package file")
        })?;

        let abs_output_dir = if let Some(dir) = output_dir {
            if !dir.exists() {
                std::fs::create_dir_all(dir)?;
            }
            dir.canonicalize()?
        } else {
            package_dir.to_path_buf()
        };

        let layout = work_layout(&abs_package_file, package_dir);
        let container_workdir = layout.workdir.display().to_string();
        let container_output_dir = "/output";

        let zoi_exe = std::env::current_exe()?;
        let zoi_exe_dir = zoi_exe
            .parent()
            .ok_or_else(|| anyhow!("Could not get zoi executable directory"))?;

        let home_dir = zoi_core::utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not get home directory"))?;
        let zoi_data_dir = zoi_core::utils::get_user_data_dir()?;

        let package_filename = abs_package_file
            .file_name()
            .ok_or_else(|| anyhow!("Invalid package file name"))?
            .to_string_lossy()
            .into_owned();
        // Signing never happens inside the sandbox: the build runs untrusted
        // package code, so the key and GPG_PASSWORD stay on the host and the
        // produced archives are signed after the sandbox exits.
        let archives_before = super::docker::snapshot_archives(&abs_output_dir);
        // An absolute path: a sysroot sandbox starts in `/`, not in the
        // package directory, so a bare file name would not be found there.
        let mut build_args = build_command_args(
            format!("{container_workdir}/{package_filename}"),
            build_type,
            platforms,
            container_output_dir,
            version_override,
            sub_packages,
            fakeroot,
            install_deps,
            test
        );
        build_args.extend(inner_args.iter().cloned());

        // Base bwrap arguments
        let sysroot = zoi_core::sysroot::get_sysroot();

        let status = if let Some(root) = &sysroot {
            let mut extra_binds = layout.rw.clone();
            extra_binds.push((
                abs_output_dir.clone(),
                PathBuf::from(container_output_dir)
            ));
            run_in_sysroot(
                root,
                &home_dir,
                &build_args,
                &extra_binds,
                &layout.ro,
                &zoi_exe,
                fakeroot
            )?
        } else {
            // Base bwrap arguments for non-sysroot build
            let mut bwrap_args = vec![
                "--unshare-all".to_string(),
                "--share-net".to_string(),
                "--new-session".to_string(),
                "--die-with-parent".to_string(),
                "--hostname".to_string(),
                "zoi-build".to_string(),
                "--dev".to_string(),
                "/dev".to_string(),
                "--proc".to_string(),
                "/proc".to_string(),
                "--tmpfs".to_string(),
                "/tmp".to_string(),
                "--tmpfs".to_string(),
                "/run".to_string(),
                "--tmpfs".to_string(),
                "/var".to_string(),
                "--ro-bind".to_string(),
                "/usr".to_string(),
                "/usr".to_string(),
                "--symlink".to_string(),
                "/usr/bin".to_string(),
                "/bin".to_string(),
                "--symlink".to_string(),
                "/usr/lib".to_string(),
                "/lib".to_string(),
                "--symlink".to_string(),
                "/usr/lib64".to_string(),
                "/lib64".to_string(),
                "--symlink".to_string(),
                "/usr/sbin".to_string(),
                "/sbin".to_string(),
                "--ro-bind".to_string(),
                "/etc".to_string(),
                "/etc".to_string(),
                "--bind".to_string(),
                abs_output_dir.display().to_string(),
                container_output_dir.to_string(),
                "--ro-bind".to_string(),
                zoi_exe_dir.display().to_string(),
                "/zoi_bin".to_string(),
                "--chdir".to_string(),
                container_workdir.clone(),
                "--setenv".to_string(),
                "PATH".to_string(),
                "/zoi_bin:/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
                "--setenv".to_string(),
                "ZOI_SKIP_LOCK".to_string(),
                "1".to_string(),
            ];

            for (host, guest) in &layout.rw {
                bwrap_args.push("--bind".to_string());
                bwrap_args.push(host.display().to_string());
                bwrap_args.push(guest.display().to_string());
            }
            for (host, guest) in &layout.ro {
                bwrap_args.push("--ro-bind".to_string());
                bwrap_args.push(host.display().to_string());
                bwrap_args.push(guest.display().to_string());
            }

            // Zoi's data directories are exposed read-only: the inner
            // `zoi package build --method native` only reads registry
            // metadata and keys from them, and package build scripts must not
            // be able to tamper with the store, databases, trust stores or
            // keyrings on the host.
            if zoi_data_dir.exists() {
                bwrap_args.push("--ro-bind".to_string());
                bwrap_args.push(zoi_data_dir.display().to_string());
                bwrap_args.push(zoi_data_dir.display().to_string());
            }

            let system_zoi = Path::new("/var/lib/zoi");
            if system_zoi.exists() {
                bwrap_args.push("--ro-bind".to_string());
                bwrap_args.push(system_zoi.display().to_string());
                bwrap_args.push(system_zoi.display().to_string());
            }

            if fakeroot {
                bwrap_args.push("--uid".to_string());
                bwrap_args.push("0".to_string());
                bwrap_args.push("--gid".to_string());
                bwrap_args.push("0".to_string());
            } else {
                let uid = nix::unistd::getuid().as_raw();
                let gid = nix::unistd::getgid().as_raw();
                bwrap_args.push("--uid".to_string());
                bwrap_args.push(uid.to_string());
                bwrap_args.push("--gid".to_string());
                bwrap_args.push(gid.to_string());
            }

            bwrap_args.push("--setenv".to_string());
            bwrap_args.push("HOME".to_string());
            bwrap_args.push(home_dir.display().to_string());

            bwrap_args.push("/zoi_bin/zoi".to_string());
            bwrap_args.extend(build_args);

            Command::new("bwrap")
                .args(&bwrap_args)
                .env_remove("GPG_PASSWORD")
                .status()?
        };

        if !status.success() {
            return Err(anyhow!(
                "Bubblewrap build failed with exit code {:?}",
                status.code()
            ));
        }

        println!("{}", "Bubblewrap build successful!".green());

        if let Some(key_id) = sign_key {
            super::docker::sign_new_archives(
                &abs_output_dir,
                &archives_before,
                &key_id,
                sign_mode
            )?;
        }

        Ok(())
    }
}

/// Options for [`run_pure`].
pub struct PureBuild<'a> {
    /// The `.pkg.lua` (or `.zsa`) file to build.
    pub package_file: &'a Path,
    /// The build type (e.g. `source`).
    pub build_type: Option<&'a str>,
    /// The platforms to build for.
    pub platforms: &'a [String],
    /// The key to sign the produced archives with, on the host.
    pub sign_key: Option<String>,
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
    /// Run the package's tests before building.
    pub test: bool,
    /// Build directly from the `.pkg.lua`, without a `.zsa` bundle.
    pub no_zsa: bool,
    /// Keep the `.zsa` bundle in the output directory.
    pub keep_zsa: bool,
    /// Secrets the build may read: their names in [`SECRETS_DIR`] and their
    /// files on the host.
    pub secrets: &'a [(String, PathBuf)]
}

/// Where a `--pure` build finds the secrets it was given: in the sandbox's
/// own `/run`, so they are never part of the sysroot or an archive.
pub const SECRETS_DIR: &str = "/run/zoi-secrets";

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
pub fn run_pure(opts: PureBuild<'_>) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = opts;
        return Err(anyhow!(
            "Bubblewrap ('bwrap') is only supported on Linux."
        ));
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

        let abs_package_file = opts.package_file.canonicalize()?;
        let package_dir = abs_package_file.parent().ok_or_else(|| {
            anyhow!("Could not get parent directory of package file")
        })?;
        let abs_output_dir = if let Some(dir) = opts.output_dir {
            if !dir.exists() {
                std::fs::create_dir_all(dir)?;
            }
            dir.canonicalize()?
        } else {
            package_dir.to_path_buf()
        };

        let layout = work_layout(&abs_package_file, package_dir);
        let container_workdir = layout.workdir.display().to_string();
        let container_output_dir = "/output";

        let zoi_exe = std::env::current_exe()?;
        let home_dir = zoi_core::utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not get home directory"))?;

        let package_filename = abs_package_file
            .file_name()
            .ok_or_else(|| anyhow!("Invalid package file name"))?
            .to_string_lossy()
            .into_owned();

        let archives_before = super::docker::snapshot_archives(&abs_output_dir);
        // The inner build is the plain two-stage `zoi package build`: given
        // the `.pkg.lua`, it bundles the `.zsa` itself, inside the sandbox.
        // The dependencies are already in the sysroot.
        let mut build_args = build_command_args(
            format!("{container_workdir}/{package_filename}"),
            opts.build_type,
            opts.platforms,
            container_output_dir,
            opts.version_override,
            opts.sub_packages,
            opts.fakeroot,
            false,
            opts.test
        );
        if opts.no_zsa {
            build_args.push("--no-zsa".to_string());
        }
        if opts.keep_zsa {
            build_args.push("--keep-zsa".to_string());
        }

        let mut extra_binds = layout.rw.clone();
        extra_binds.push((
            abs_output_dir.clone(),
            PathBuf::from(container_output_dir)
        ));
        let mut ro_binds = layout.ro.clone();
        ro_binds.extend(opts.secrets.iter().map(|(name, file)| {
            (file.clone(), Path::new(SECRETS_DIR).join(name))
        }));
        let status = run_in_sysroot(
            &root,
            &home_dir,
            &build_args,
            &extra_binds,
            &ro_binds,
            &zoi_exe,
            opts.fakeroot
        )?;

        if !status.success() {
            return Err(anyhow!(
                "Bubblewrap build failed with exit code {:?}",
                status.code()
            ));
        }

        println!("{}", "Bubblewrap build successful!".green());

        if let Some(key_id) = opts.sign_key {
            super::docker::sign_new_archives(
                &abs_output_dir,
                &archives_before,
                &key_id,
                opts.sign_mode
            )?;
        }

        Ok(())
    }
}

/// Runs `zoi` with `args` inside the sysroot `root`, with the package and
/// output directories bound in by `extra_binds` (writable) and `extra_ro_binds`
/// (read-only: the registry's shared modules).
///
/// The Zoi binary `zoi_exe` is bound read-only as `/zoi_bin/zoi`, alone: its
/// directory (`/usr/bin` on most hosts) would put every host tool in front of
/// the sysroot's on `PATH`, and a writable bind would let the build change
/// them.
#[cfg(target_os = "linux")]
fn run_in_sysroot(
    root: &Path,
    home_dir: &Path,
    args: &[String],
    extra_binds: &[(PathBuf, PathBuf)],
    extra_ro_binds: &[(PathBuf, PathBuf)],
    zoi_exe: &Path,
    fakeroot: bool
) -> Result<std::process::ExitStatus> {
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
    envs.insert("HOME".to_string(), home_dir.display().to_string());

    let mut ro_binds =
        vec![(zoi_exe.to_path_buf(), PathBuf::from("/zoi_bin/zoi"))];
    ro_binds.extend_from_slice(extra_ro_binds);
    let mut cmd = zoi_sandbox::wrap_build_command_in_root(
        root,
        Path::new("/zoi_bin/zoi"),
        args,
        &envs,
        extra_binds,
        &ro_binds,
        fakeroot
    )?;
    Ok(cmd.env_remove("GPG_PASSWORD").status()?)
}

#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
/// Builds the argument vector passed directly to `zoi` inside Bubblewrap.
///
/// Signing options are intentionally not forwarded: archives are signed on the
/// host after the sandbox exits.
fn build_command_args(
    package_filename: String,
    build_type: Option<&str>,
    platforms: &[String],
    output_dir: &str,
    version_override: Option<&str>,
    sub_packages: Option<Vec<String>>,
    fakeroot: bool,
    install_deps: bool,
    test: bool
) -> Vec<String> {
    let mut args = vec![
        "package".to_string(),
        "build".to_string(),
        package_filename,
        "--output-dir".to_string(),
        output_dir.to_string(),
        "--method".to_string(),
        "native".to_string(),
    ];

    if let Some(build_type) = build_type {
        args.extend(["--type".to_string(), build_type.to_string()]);
    }
    for platform in platforms {
        args.extend(["--platform".to_string(), platform.clone()]);
    }
    if let Some(version_override) = version_override {
        args.extend([
            "--version-override".to_string(),
            version_override.to_string()
        ]);
    }
    if let Some(sub_packages) = sub_packages {
        for sub_package in sub_packages {
            args.extend(["--sub".to_string(), sub_package]);
        }
    }
    if fakeroot {
        args.push("--fakeroot".to_string());
    }
    if install_deps {
        args.push("--install-deps".to_string());
    }
    if test {
        args.push("--test".to_string());
    }

    args
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{WorkLayout, build_command_args, work_layout};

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

    #[test]
    fn build_arguments_keep_shell_syntax_as_data() {
        let args = build_command_args(
            "package; touch /tmp/pwned.pkg.lua".to_string(),
            Some("source; id"),
            &["linux-amd64; id".to_string()],
            "/output",
            Some("1.0.0; id"),
            Some(vec!["sub; id".to_string()]),
            true,
            true,
            true
        );

        assert!(
            args.contains(&"package; touch /tmp/pwned.pkg.lua".to_string())
        );
        assert!(args.contains(&"source; id".to_string()));
        assert!(args.contains(&"linux-amd64; id".to_string()));
        assert!(args.contains(&"1.0.0; id".to_string()));
        assert!(args.contains(&"sub; id".to_string()));
        assert!(!args.iter().any(|a| a == "--sign" || a == "--sign-mode"));
    }
}
