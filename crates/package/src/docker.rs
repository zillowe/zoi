//! Containerized package builds using Docker.
//!
//! This module allows building Zoi packages inside a Docker container.
//! This is useful for cross-compilation, ensuring a clean and consistent
//! build environment, and for building packages for different Linux
//! distributions from a single host.

use std::path::Path;
use std::process::Command;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::{types, utils};

use super::isolated::{CONTAINER_OUTPUT_DIR, IsolatedOutput};

/// Prepares the container and builds the package in it, as root: package
/// managers need it. The archives are handed to whoever owns the output
/// directory at the end, also when the build fails. (With a rootless Docker
/// that is root in the container, the user outside.)
///
/// The recipe's directory is mounted read-only and copied: as root, the
/// recipe's own code could otherwise leave files in it on the host that
/// belong to root, or run with its rights.
///
/// The Zoi that was started is used when it runs in the image, so both
/// sides are the same version; otherwise the latest release is installed.
const CONTAINER_SCRIPT: &str = r#"set -e
trap 'chown -R "$(stat -c %u:%g /output)" /output' EXIT
cp -a /zoi_src/. .
if command -v pacman >/dev/null 2>&1; then
  pacman -Sy --noconfirm --needed base-devel git curl zstd gnupg ca-certificates sudo
elif command -v apt-get >/dev/null 2>&1; then
  apt-get update
  apt-get install -y build-essential git curl zstd gnupg ca-certificates sudo
elif command -v dnf >/dev/null 2>&1; then
  dnf install -y @development-tools git zstd gnupg2 ca-certificates sudo
  command -v curl >/dev/null 2>&1 || dnf install -y curl
elif command -v apk >/dev/null 2>&1; then
  apk add --update bash build-base git curl zstd gnupg ca-certificates sudo
fi
if [ -x /zoi_bin/zoi ] && /zoi_bin/zoi --version >/dev/null 2>&1; then
  PATH="/zoi_bin:$PATH"
else
  curl -fsSL https://zillowe.pages.dev/scripts/zoi/install.sh | bash
  PATH="$HOME/.local/bin:/usr/local/bin:$PATH"
fi
export PATH
zoi sync
zoi package build "$@"
"#;

/// Runs the package build process inside a Docker container.
///
/// The container runs `zoi package build` on the package; `inner_args`
/// (such as `--no-zsa` or `--keep-zsa`) are passed on to it. Given a
/// `.pkg.lua`, that inner build bundles the `.zsa` itself, so `prepare()`
/// runs inside the container, never on the host.
///
/// # Errors
///
/// Returns an error if the Docker image cannot be built or the container fails
/// to run.
pub fn run(
    package_file: &Path,
    build_type: Option<&str>,
    platforms: &[String],
    sign_key: Option<&str>,
    sign_mode: types::SignMode,
    output_dir: Option<&Path>,
    version_override: Option<&str>,
    sub_packages: Option<Vec<String>>,
    image: &str,
    fakeroot: bool,
    install_deps: bool,
    test: bool,
    inner_args: &[String]
) -> Result<()> {
    println!("{} Building package using Docker...", "::".bold().blue());
    println!("Image: {}", image.cyan());

    if !utils::command_exists("docker") {
        return Err(anyhow!(
            "Docker is not installed or not in PATH. Please install Docker to \
             use this method."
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

    // The recipe's directory, and its registry's shared modules when it
    // loads them (see [`super::bwrap::work_layout`]).
    let layout = super::bwrap::work_layout(&abs_package_file, package_dir);
    // Docker always runs Linux, whatever the host is.
    let platform = utils::get_platform()?;
    let platform = platform
        .rsplit_once('-')
        .map_or_else(|| platform.clone(), |(_, arch)| format!("linux-{arch}"));
    let output = IsolatedOutput::prepare(
        &abs_package_file,
        platforms,
        &platform,
        version_override,
        &abs_output_dir
    )?;

    let package_filename = abs_package_file
        .file_name()
        .ok_or_else(|| anyhow!("Invalid package file name"))?
        .to_string_lossy()
        .into_owned();
    let mut build_args = build_command_args(
        package_filename,
        build_type,
        platforms,
        CONTAINER_OUTPUT_DIR,
        version_override,
        sub_packages,
        fakeroot,
        install_deps,
        test
    );
    build_args.extend(inner_args.iter().cloned());

    // A binary of another system does not run in the container.
    let zoi_exe = if cfg!(target_os = "linux") {
        std::env::current_exe().ok()
    } else {
        None
    };
    let docker_args = docker_run_args(
        &layout,
        output.path(),
        zoi_exe.as_deref(),
        image,
        build_args
    );

    // Checked here: a wrong one would only be noticed inside.
    super::source_date::from_environment()?;

    println!("Running docker command: {}", "docker".cyan());
    let status = Command::new("docker")
        .args(&docker_args)
        .env_remove("GPG_PASSWORD")
        .status()?;

    if !status.success() {
        return Err(anyhow!(
            "Docker build failed with exit code {:?}",
            status.code()
        ));
    }

    println!("{}", "Docker build successful!".green());

    // The keys and their passphrases are deliberately not passed into the
    // container, which runs untrusted package code: the archives are signed
    // here.
    output.deliver(sign_key, sign_mode)
}

/// The arguments of `docker` that build in `image` with `build_args`, the
/// arguments of `zoi package build`: `layout` is what the container sees of
/// the recipe, `output_dir` where it writes, and `zoi_exe` the Zoi binary to
/// use when it runs there.
fn docker_run_args(
    layout: &super::bwrap::WorkLayout,
    output_dir: &Path,
    zoi_exe: Option<&Path>,
    image: &str,
    build_args: Vec<String>
) -> Vec<String> {
    let mut docker_args = vec!["run".to_string(), "--rm".to_string()];
    let mut bind = |host: &Path, guest: &Path, options: &str| {
        docker_args.push("-v".to_string());
        docker_args.push(format!(
            "{}:{}{options}",
            host.display(),
            guest.display()
        ));
    };
    // Copied to the working directory by the script.
    for (host, _) in &layout.rw {
        bind(host, Path::new("/zoi_src"), ":ro");
    }
    for (host, guest) in &layout.ro {
        bind(host, guest, ":ro");
    }
    bind(output_dir, Path::new(CONTAINER_OUTPUT_DIR), "");
    if let Some(zoi_exe) = zoi_exe {
        bind(zoi_exe, Path::new("/zoi_bin/zoi"), ":ro");
    }
    docker_args.extend([
        // Passed on when it is set.
        "--env".to_string(),
        super::source_date::VARIABLE.to_string(),
        // Whatever user the image names.
        "--user".to_string(),
        "0:0".to_string(),
        "-w".to_string(),
        layout.workdir.display().to_string(),
        image.to_string(),
        "sh".to_string(),
        "-c".to_string(),
        CONTAINER_SCRIPT.to_string(),
        "zoi-package-build".to_string()
    ]);
    docker_args.extend(build_args);
    docker_args
}

#[allow(clippy::too_many_arguments)]
/// Builds the argument vector forwarded by the Docker bootstrap shell.
///
/// Signing options are intentionally not forwarded: archives are signed on the
/// host after the container exits (see [`IsolatedOutput::deliver`]).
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
        package_filename,
        "--output-dir".to_string(),
        output_dir.to_string(),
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
    use std::path::Path;

    use super::build_command_args;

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
    }

    #[test]
    fn signing_is_never_forwarded_into_the_container() {
        let args = build_command_args(
            "pkg.pkg.lua".to_string(),
            None,
            &[],
            "/output",
            None,
            None,
            false,
            false,
            false
        );
        assert!(!args.iter().any(|a| a == "--sign" || a == "--sign-mode"));
    }

    #[test]
    fn the_container_gets_a_private_output_directory_and_root() {
        let layout = super::super::bwrap::WorkLayout {
            workdir: "/work".into(),
            rw: vec![("/src/demo".into(), "/work".into())],
            ro: Vec::new()
        };
        let args = super::docker_run_args(
            &layout,
            Path::new("/var/tmp/zoi-output-1"),
            Some(Path::new("/usr/bin/zoi")),
            "debian",
            vec!["demo.pkg.lua".to_string()]
        );
        let has = |a: &str, b: &str| {
            args.windows(2)
                .any(|w| matches!(w, [x, y] if x == a && y == b))
        };
        // Root in the container must not write to the host's files.
        assert!(has("-v", "/src/demo:/zoi_src:ro"), "{args:?}");
        assert!(has("-w", "/work"), "{args:?}");
        assert!(has("-v", "/var/tmp/zoi-output-1:/output"), "{args:?}");
        assert!(has("-v", "/usr/bin/zoi:/zoi_bin/zoi:ro"), "{args:?}");
        // The package managers of the script need root.
        assert!(has("--user", "0:0"), "{args:?}");
        assert!(has("zoi-package-build", "demo.pkg.lua"), "{args:?}");
    }
}
