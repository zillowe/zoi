//! Integration tests for `zoi package build --pure` dependency handling.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tempfile::tempdir;
use zoi::cmd::package::build::{
    BuildCommand, SignModeArg, collect_build_dependencies, run
};
use zoi::pkg::dependencies::parse_dependency_string;
use zoi::pkg::install::dep_install::install_dependency;
use zoi::pkg::package::build::non_zoi_dependencies;
use zoi::pkg::sysroot;
use zoi::pkg::types::Scope;

mod common;

const METADATA: &str = r#"
metadata({
    name = "purepkg",
    repo = "core",
    version = "1.0.0",
    description = "pure build test",
    license = "MIT",
    maintainer = { name = "test", email = "test@example.com" },
    platforms = { "linux-amd64", "linux-arm64" },
    types = { "source" },
})
"#;

fn lua_list(deps: &[&str]) -> String {
    deps.iter()
        .map(|d| format!("\"{d}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn write_raw_package(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("purepkg.pkg.lua");
    fs::write(
        &path,
        format!("{METADATA}\n{body}\nfunction package() end\n")
    )
    .expect("failed to write package file");
    path
}

fn write_package(dir: &Path, build_deps: &[&str]) -> PathBuf {
    write_raw_package(
        dir,
        &format!(
            r"
dependencies({{
    build = {{
        types = {{
            source = {{
                required = {{ {} }},
            }},
        }},
    }},
}})
",
            lua_list(build_deps)
        )
    )
}

fn pure_args(package_file: PathBuf) -> BuildCommand {
    BuildCommand {
        package_file,
        verbose: false,
        r#type: None,
        platform: vec!["linux-amd64".to_string()],
        sub: None,
        sign: None,
        sign_mode: SignModeArg::Embed,
        test: false,
        output_dir: None,
        install_deps: false,
        version_override: None,
        method: "native".to_string(),
        image: None,
        fakeroot: false,
        pure: true,
        root_package: "@core/base:dev".to_string(),
        no_zsa: false,
        keep_zsa: false,
        offline_build: false,
        secret: Vec::new()
    }
}

/// Gives the host (the test's own home) a synced registry, which a pure
/// build copies into its sysroot.
fn sync_host_registry() {
    let registry = zoi::pkg::resolve::get_host_db_root()
        .expect("host database")
        .join("testreg");
    fs::create_dir_all(&registry).expect("registry");
    fs::write(registry.join("repo.yaml"), "name: testreg\n")
        .expect("repo.yaml");
}

/// Asserts the pure build left no global state behind.
fn assert_pure_state_cleared() {
    assert!(sysroot::get_sysroot().is_none(), "sysroot was not cleared");
    assert!(
        !sysroot::host_managers_denied(),
        "host manager restriction was not cleared"
    );
}

#[test]
fn non_zoi_dependencies_keeps_only_foreign_managers() {
    let deps = vec![
        "zoi:@core/gcc".to_string(),
        "@core/make".to_string(),
        "pacman:gcc".to_string(),
        "native:make".to_string(),
        "apt:build-essential".to_string(),
        "pacman:gcc".to_string(),
    ];

    let foreign = non_zoi_dependencies(&deps).expect("parse failed");

    assert_eq!(
        foreign,
        vec![
            "pacman:gcc".to_string(),
            "native:make".to_string(),
            "apt:build-essential".to_string(),
        ]
    );
}

#[test]
fn non_zoi_dependencies_accepts_pure_zoi_set() {
    let deps = vec![
        "zoi:@core/gcc".to_string(),
        "zoi:@core/base:dev".to_string(),
        "@core/pkgconf>=2.0".to_string(),
    ];

    assert_eq!(
        non_zoi_dependencies(&deps).expect("parse failed"),
        [] as [std::string::String; 0]
    );
}

#[test]
fn pure_build_rejects_host_manager_dependencies() {
    let _ctx = common::TestContextGuard::acquire();
    sysroot::clear_sysroot();
    sync_host_registry();
    let tmp = tempdir().expect("failed to create temp dir");
    let pkg = write_package(
        tmp.path(),
        &["zoi:@core/gcc", "pacman:make", "pacman:patch"]
    );

    let err = run(pure_args(pkg)).expect_err("pure build should be rejected");
    let msg = err.to_string();

    assert!(msg.contains("--pure"), "unexpected error: {msg}");
    assert!(msg.contains("pacman:make"), "unexpected error: {msg}");
    assert!(msg.contains("pacman:patch"), "unexpected error: {msg}");
    assert!(!msg.contains("zoi:@core/gcc"), "unexpected error: {msg}");
    assert_pure_state_cleared();
}

#[test]
fn pure_build_rejects_host_manager_test_only_dependencies() {
    let _ctx = common::TestContextGuard::acquire();
    sysroot::clear_sysroot();
    sync_host_registry();
    let tmp = tempdir().expect("failed to create temp dir");
    // No build dependencies at all, only test dependencies.
    let pkg = write_raw_package(
        tmp.path(),
        r#"
dependencies({
    test = {
        required = { "pacman:check" },
    },
})
"#
    );
    let mut args = pure_args(pkg);
    args.test = true;

    let err = run(args).expect_err("pure build should be rejected");
    let msg = err.to_string();

    assert!(msg.contains("--pure"), "unexpected error: {msg}");
    assert!(msg.contains("pacman:check"), "unexpected error: {msg}");
    assert_pure_state_cleared();
}

#[test]
fn pure_build_resolves_dependencies_for_the_zoios_target() {
    let _ctx = common::TestContextGuard::acquire();
    sysroot::clear_sysroot();
    sync_host_registry();
    let tmp = tempdir().expect("failed to create temp dir");
    // Zoi dependencies on ZoiOS, host-manager dependencies elsewhere. The
    // pure sysroot is ZoiOS, so the check must accept this package on any
    // build host.
    let pkg = write_raw_package(
        tmp.path(),
        r#"
local deps = { "pacman:make" }
if SYSTEM.DISTRO == "zoios" then
    deps = { "zoi:@core/make" }
end

dependencies({
    build = {
        types = {
            source = {
                required = deps,
            },
        },
    },
})
"#
    );
    let mut args = pure_args(pkg);
    // A host-manager root package fails fast and offline, after the
    // dependency check has passed.
    args.root_package = "pacman:base-devel".to_string();

    let err = run(args).expect_err("host-manager root package must fail");
    let msg = err.to_string();

    assert!(
        !msg.contains("--pure builds can only use Zoi build dependencies"),
        "ZoiOS-target dependencies were rejected: {msg}"
    );
    assert!(
        msg.contains("not allowed in an isolated (--pure) build"),
        "unexpected error: {msg}"
    );
    assert_pure_state_cleared();
}

#[test]
fn host_managers_denied_blocks_nested_dependency_installs() {
    let _ctx = common::TestContextGuard::acquire();
    sysroot::set_host_managers_denied(true);

    let dep = parse_dependency_string("apt:build-essential").expect("parse");
    let result = install_dependency(
        &dep,
        "zoi:@core/tool",
        Scope::System,
        true,
        true,
        &Mutex::new(HashSet::new()),
        &mut Vec::new(),
        None
    );
    sysroot::set_host_managers_denied(false);

    let msg = result.expect_err("host manager must be denied").to_string();
    assert!(
        msg.contains("apt:build-essential"),
        "unexpected error: {msg}"
    );
    assert!(msg.contains("zoi:@core/tool"), "unexpected error: {msg}");
    assert!(
        msg.contains("not allowed in an isolated (--pure) build"),
        "unexpected error: {msg}"
    );
}

#[test]
fn build_dependencies_are_grouped_per_platform() {
    let _ctx = common::TestContextGuard::acquire();
    sysroot::clear_sysroot();
    let tmp = tempdir().expect("failed to create temp dir");
    let pkg = write_package(tmp.path(), &["zoi:@core/make", "zoi:@core/make"]);
    let mut args = pure_args(pkg);
    args.platform = vec!["linux-amd64".to_string(), "linux-arm64".to_string()];

    let sets = collect_build_dependencies(&args, false).expect("collect");

    // One set per platform, so each platform's requirements are installed
    // with their own de-duplication state; duplicates within a platform are
    // dropped.
    assert_eq!(
        sets,
        vec![
            vec!["zoi:@core/make".to_string()],
            vec!["zoi:@core/make".to_string()],
        ]
    );
}

#[test]
fn pure_build_still_rejects_docker_method() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let pkg = write_package(tmp.path(), &["pacman:make"]);
    let mut args = pure_args(pkg);
    args.method = "docker".to_string();

    let err = run(args).expect_err("docker + pure should be rejected");
    assert!(err.to_string().contains("--method docker"));
}

/// `--offline-build` is an error where Zoi has no sandbox to take the
/// network from, instead of doing nothing.
#[test]
fn an_offline_build_needs_a_sandbox() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let pkg = write_package(tmp.path(), &[]);
    for method in ["native", "docker"] {
        let mut args = pure_args(pkg.clone());
        args.pure = false;
        args.method = method.to_string();
        args.offline_build = true;
        let err = run(args).expect_err("there is no sandbox");
        assert!(err.to_string().contains("--pure"), "{method}: {err}");
    }
}

/// `build_network` counts for each platform by itself.
#[test]
fn an_offline_build_asks_the_recipe_for_each_platform() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let pkg = tmp.path().join("net.pkg.lua");
    fs::write(
        &pkg,
        "metadata({ name = 'net', maintainer = { name = 't', email = \
         't@example.com' }, repo = 'core', version = '1', description = 'x', \
         license = 'MIT', platforms = { 'linux-amd64', 'linux-arm64' }, types \
         = { 'source' }, build_network = SYSTEM.ARCH == 'arm64' })\n"
    )
    .expect("recipe");
    let mut args = pure_args(pkg);
    args.offline_build = true;
    args.platform = vec!["linux-amd64".into(), "linux-arm64".into()];
    let (offline, online) =
        zoi::cmd::package::build::split_by_network(&args).expect("split");
    assert_eq!(offline, ["linux-amd64"]);
    assert_eq!(online, ["linux-arm64"]);
}

#[test]
fn run_pure_requires_a_prepared_sysroot() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    sysroot::clear_sysroot();

    let pkg = write_package(tmp.path(), &[]);
    let err = zoi::pkg::package::bwrap::run_pure(
        &zoi::pkg::package::bwrap::SandboxedBuild {
            package_file: &pkg,
            build_type: Some("source"),
            platforms: &["current".to_string()],
            sign_key: None,
            sign_mode: zoi::pkg::types::SignMode::Embed,
            output_dir: Some(tmp.path()),
            version_override: None,
            sub_packages: None,
            fakeroot: false,
            install_deps: false,
            test: false,
            no_zsa: false,
            keep_zsa: true,
            several: false,
            offline: false,
            secrets: &[]
        }
    )
    .expect_err("a pure build without its sysroot must be refused");

    // On Linux the missing sysroot is reported; elsewhere Bubblewrap itself
    // is unavailable. Either way nothing may run on the host.
    let msg = err.to_string();
    assert!(
        msg.contains("sysroot") || msg.contains("only supported on Linux"),
        "unexpected error: {msg}"
    );
}

#[test]
fn secrets_need_a_name_and_an_existing_file() {
    use zoi::cmd::package::build::parse_secrets;

    let tmp = tempdir().expect("temp dir");
    let key = tmp.path().join("key.pem");
    fs::write(&key, "secret").expect("write key");
    let parse = |arg: String| parse_secrets(&[arg]);

    let secrets = parse(format!("livepatch.pem={}", key.display()))
        .expect("a valid secret");
    assert_eq!(
        secrets,
        [(
            "livepatch.pem".to_string(),
            key.canonicalize().expect("canonical path")
        )]
    );
    for wrong in [
        key.display().to_string(),
        format!("={}", key.display()),
        format!("../key={}", key.display()),
        format!("a/b={}", key.display()),
        format!("key={}", tmp.path().join("missing").display())
    ] {
        assert!(parse(wrong.clone()).is_err(), "{wrong}");
    }
}

/// What a pure build found at each step.
#[cfg(target_os = "linux")]
struct Found {
    /// `SYSTEM.DISTRO` for the first recipe, in the empty sysroot.
    distro: String,
    /// The sysroot's `/etc/os-release` when the build starts.
    os_release: String,
    /// The programs in the sysroot's `/usr/bin` then.
    programs: Vec<String>
}

/// Runs a pure build whose base environment is a package with a program,
/// and with the `/etc/os-release` `ships`, if any. Its `bwrap` only tells
/// what it finds in the sysroot.
#[cfg(target_os = "linux")]
fn pure_build_on_a_base(ships: Option<&str>) -> Found {
    use std::os::unix::fs::PermissionsExt;

    let mut ctx = common::TestContextGuard::acquire();
    sysroot::clear_sysroot();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("path");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let bwrap = bin.join("bwrap");
    let script = r#"#!/bin/sh
for dir; do
    case $dir in
        /?*) ;;
        *) continue ;;
    esac
    if [ -e "$dir/etc/zoi" ] && [ -f "$dir/etc/os-release" ]; then
        cat "$dir/etc/os-release" > 'ROOT/os-release'
        ls "$dir/usr/bin" > 'ROOT/programs'
    fi
done
exit 1
"#;
    fs::write(&bwrap, script.replace("ROOT", &root.to_string_lossy()))
        .expect("bwrap");
    fs::set_permissions(&bwrap, fs::Permissions::from_mode(0o755))
        .expect("chmod");
    let path = std::env::var("PATH").unwrap_or_default();
    ctx.set_env_var("PATH", format!("{}:{path}", bin.display()));
    ctx.set_env_var("HOME", root.join("home"));
    sync_host_registry();

    let base = root.join("base.pkg.lua");
    let recipe = r#"metadata({
    name = "base", repo = "core", version = "1.0.0",
    description = "test fixture", types = { "source" },
    maintainer = { name = "test", email = "test" },
    bins = { "basetool" }
})
function build()
    cmd("echo " .. tostring(SYSTEM.DISTRO) .. " > 'ROOT/distro'")
    cmd("printf '#!/bin/sh\\n' > basetool && chmod 755 basetool")
    cmd("printf '%s' 'SHIPS' > os-release")
end
function package()
    zcp("basetool", "${pkgstore}/bin/basetool")
    INSTALL
end
"#;
    let install = if ships.is_some() {
        r#"zcp("os-release", "${usrroot}/etc/os-release")"#
    } else {
        ""
    };
    let recipe = recipe
        .replace("ROOT", &root.to_string_lossy())
        .replace("SHIPS", ships.unwrap_or_default())
        .replace("INSTALL", install);
    fs::write(&base, recipe).expect("recipe");
    let mut args = pure_args(write_package(&root, &[]));
    args.root_package = format!("zoi:{}", base.display());
    args.platform = vec!["current".to_string()];
    args.output_dir = Some(root.join("out"));

    let error = run(args).expect_err("nothing was built");
    assert_pure_state_cleared();
    let read = |name: &str| {
        fs::read_to_string(root.join(name))
            .unwrap_or_else(|e| panic!("{name}: {e}: {error:#}"))
    };
    Found {
        distro: read("distro").trim().to_string(),
        os_release: read("os-release"),
        programs: read("programs").lines().map(str::to_string).collect()
    }
}

/// `/etc/os-release` belongs to a package of the distribution: one in the
/// build environment installs its own, with nothing in its way. Until then
/// the empty root counts as `ZoiOS`.
#[test]
#[cfg(target_os = "linux")]
fn a_pure_build_has_the_os_release_of_its_packages() {
    let found = pure_build_on_a_base(Some("ID=parlex"));
    assert_eq!(found.distro, "zoios");
    assert_eq!(found.os_release, "ID=parlex");
    assert_eq!(found.programs, ["basetool"]);
}

/// Without such a package, the environment still says that it is `ZoiOS`,
/// from the first recipe to the build.
#[test]
#[cfg(target_os = "linux")]
fn a_pure_build_is_on_zoios_without_an_os_release() {
    let found = pure_build_on_a_base(None);
    assert_eq!(found.distro, "zoios");
    assert!(
        found.os_release.contains("ID=zoios\n"),
        "{}",
        found.os_release
    );
    assert_eq!(found.programs, ["basetool"]);
}
