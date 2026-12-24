//! Regression tests for `zoi package build` and `bundle`: the build type the
//! two stages use, which local files a bundle takes, how often `prepare()` and
//! `build()` run, ownership recorded with `zchown`, and output directories.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;

mod common;

/// The `BuildCommand` for `pkg_lua`, building into `out`.
fn build_args(
    pkg_lua: &Path,
    out: Option<PathBuf>
) -> zoi::cmd::package::build::BuildCommand {
    zoi::cmd::package::build::BuildCommand {
        package_file: pkg_lua.to_path_buf(),
        verbose: false,
        r#type: None,
        platform: vec!["current".to_string()],
        sub: None,
        sign: None,
        sign_mode: zoi::cmd::package::build::SignModeArg::Embed,
        test: false,
        output_dir: out,
        install_deps: false,
        version_override: None,
        method: "native".to_string(),
        image: None,
        fakeroot: false,
        pure: false,
        root_package: "@core/base:dev".to_string(),
        no_zsa: false,
        keep_zsa: false,
        secret: Vec::new()
    }
}

/// Writes `<dir>/<name>.pkg.lua` with the common metadata plus `extra`
/// metadata fields and `body` (the lifecycle functions).
fn write_recipe(dir: &Path, name: &str, extra: &str, body: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("mkdir");
    let path = dir.join(format!("{name}.pkg.lua"));
    fs::write(
        &path,
        format!(
            r#"
metadata({{
  name = "{name}", repo = "community", version = "2.5.0",
  description = "test", license = "MIT",
  maintainer = {{ name = "x", email = "x@example.org" }},
  {extra}
}})
{body}
"#
        )
    )
    .expect("write recipe");
    path
}

/// The destinations listed in the `.files` sidecar of `archive`.
fn listed_files(archive: &Path) -> String {
    fs::read_to_string(format!("{}.files", archive.display()))
        .expect("read .files")
}

/// The current platform.
fn platform() -> String {
    zoi::utils::get_platform().expect("platform")
}

/// Without `--type`, both stages use the same type: `prepare()` used to run
/// with `source` while `package()` ran with `pre-compiled`, which produced an
/// empty archive reported as a success.
#[test]
fn default_build_type_is_the_same_in_both_stages() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let pkg_lua = write_recipe(
        &tmp.path().join("t2"),
        "t2",
        r#"types = { "source", "pre-compiled" },"#,
        r#"
function prepare()
  cmd("mkdir -p " .. BUILD_TYPE .. " && echo bin > " .. BUILD_TYPE .. "/tool",
      { check = true })
end
function package()
  zcp(BUILD_TYPE .. "/tool", "${pkgstore}/bin/tool")
end
"#
    );
    let out = tmp.path().join("out");
    zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out.clone())))
        .expect("build");
    let archive = out.join(format!("t2-2.5.0-1-{}.zpa", platform()));
    assert!(listed_files(&archive).contains("${pkgstore}/bin/tool"));
}

/// A bare file name (`zoi package build foo.pkg.lua`) still bundles the
/// package's local files: its parent is the empty path, which `read_dir`
/// refused.
#[test]
fn bare_file_name_bundles_local_assets() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = tmp.path().join("t3");
    write_recipe(
        &dir,
        "t3",
        r#"types = { "source" },"#,
        r#"
function package()
  zcp("asset.txt", "${pkgstore}/share/asset.txt")
end
"#
    );
    fs::write(dir.join("asset.txt"), "asset").expect("write asset");
    ctx.set_current_dir(&dir);

    zoi::cmd::package::build::run(build_args(Path::new("t3.pkg.lua"), None))
        .expect("build from a bare file name");
    let archive = dir.join(format!("t3-2.5.0-1-{}.zpa", platform()));
    assert!(listed_files(&archive).contains("${pkgstore}/share/asset.txt"));
}

/// Archives, sidecars and the output directory of earlier builds are not
/// bundled into the next source archive.
#[test]
fn bundles_leave_out_earlier_build_outputs() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = tmp.path().join("pkg");
    let pkg_lua = write_recipe(
        &dir,
        "pkg",
        r#"types = { "source" },"#,
        r#"function package() zcp("asset.txt", "${pkgstore}/asset.txt") end"#
    );
    fs::write(dir.join("asset.txt"), "asset").expect("write");
    for old in [
        "pkg-1.0.0-1-linux-amd64.zpa",
        "pkg-1.0.0-1-linux-amd64.zpa.hash",
        "pkg-1.0.0-1-linux-amd64.zpa.files",
        "pkg-1.0.0-1-linux-amd64.zpa.size",
        "pkg-1.0.0-1-linux-amd64.zpa.sig",
        "pkg-1.0.0-1.zsa",
        "pkg-1.0.0-1-linux-amd64.zdelta"
    ] {
        fs::write(dir.join(old), "old").expect("write old output");
    }
    let out = dir.join("out");
    fs::create_dir_all(&out).expect("mkdir out");
    fs::write(out.join("leftover.txt"), "x").expect("write");

    let bundle_dir = tmp.path().join("bundle");
    let zsa = zoi::pkg::package::bundle::run_excluding(
        &pkg_lua,
        Some(&bundle_dir),
        None,
        zoi::pkg::types::SignMode::Embed,
        None,
        None,
        std::slice::from_ref(&out)
    )
    .expect("bundle");

    let file = fs::File::open(&zsa).expect("open zsa");
    let mut archive = tar::Archive::new(
        zstd::stream::read::Decoder::new(file).expect("zstd")
    );
    let names: Vec<String> = archive
        .entries()
        .expect("entries")
        .map(|e| {
            e.expect("entry")
                .path()
                .expect("path")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(names.iter().any(|n| n == "asset.txt"), "{names:?}");
    assert!(names.iter().any(|n| n == "pkg.pkg.lua"), "{names:?}");
    for name in &names {
        assert!(
            !zoi::pkg::package::bundle::is_build_output(name)
                && !name.starts_with("out"),
            "earlier output bundled: {name}"
        );
    }
}

/// A `zcp` whose source does not exist fails the build instead of being
/// skipped.
#[test]
fn missing_zcp_source_fails_the_build() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let pkg_lua = write_recipe(
        &tmp.path().join("t4"),
        "t4",
        r#"types = { "source" },"#,
        r#"function package() zcp("does-not-exist", "${pkgstore}/x") end"#
    );
    assert!(
        zoi::cmd::package::build::run(build_args(
            &pkg_lua,
            Some(tmp.path().join("out"))
        ))
        .is_err(),
        "a missing zcp source must fail the build"
    );
}

/// A split package runs `prepare()` and `build()` once, without a
/// sub-package, with `ZOI.VERSION` set, in both the default and the
/// `--no-zsa` build; `package()` runs per sub-package.
#[test]
fn split_packages_prepare_and_build_once() {
    for no_zsa in [false, true] {
        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        ctx.set_env_var("HOME", tmp.path());
        let pkg_lua = write_recipe(
            &tmp.path().join("t7"),
            "t7",
            r#"types = { "source" }, sub_packages = { "main", "extra" },
  main_subs = { "main" },"#,
            r#"
function prepare(args)
  if args.sub ~= nil or SUBPKG ~= nil then error("prepare got a sub") end
  if ZOI.VERSION ~= "2.5.0" then
    error("ZOI.VERSION is " .. tostring(ZOI.VERSION))
  end
  -- Fails when run a second time in the same directory.
  cmd("mkdir src && echo main > src/main && echo extra > src/extra",
      { check = true })
end
function build(args)
  if args.sub ~= nil then error("build got a sub") end
  cmd("mkdir built", { check = true })
end
function package(args)
  zcp("src/" .. args.sub, "${pkgstore}/share/" .. args.sub)
end
"#
        );
        let out = tmp.path().join("out");
        let mut args = build_args(&pkg_lua, Some(out.clone()));
        args.no_zsa = no_zsa;
        zoi::cmd::package::build::run(args).expect("split build");
        for sub in ["main", "extra"] {
            let archive =
                out.join(format!("t7-2.5.0-1-{}.{sub}.zpa", platform()));
            assert!(
                listed_files(&archive)
                    .contains(&format!("${{pkgstore}}/share/{sub}")),
                "{sub} (no_zsa = {no_zsa})"
            );
        }
    }
}

/// `-o` names a directory that does not exist yet: it is created.
#[test]
fn missing_output_directory_is_created() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let pkg_lua = write_recipe(
        &tmp.path().join("t1"),
        "t1",
        r#"types = { "source" },"#,
        r#"
function prepare() cmd("echo hi > hello", { check = true }) end
function package() zcp("hello", "${pkgstore}/bin/hello") end
"#
    );
    for no_zsa in [false, true] {
        let out = tmp.path().join(format!("new/{no_zsa}/out"));
        let mut args = build_args(&pkg_lua, Some(out.clone()));
        args.no_zsa = no_zsa;
        zoi::cmd::package::build::run(args).expect("build");
        assert!(out.join(format!("t1-2.5.0-1-{}.zpa", platform())).is_file());
    }
}

/// `zchown` records the owner in the archive instead of running `chown`
/// while building (which fails for an unprivileged builder), and nothing
/// else records the builder's own account.
#[test]
fn zchown_is_recorded_not_applied() {
    let _ctx = common::TestContextGuard::acquire();
    let build = tempdir().expect("tempdir");
    let staging = build.path().join("staging");
    fs::write(build.path().join("f"), "x").expect("write");
    fs::write(build.path().join("g"), "y").expect("write");

    let lua = mlua::Lua::new();
    zoi::pkg::lua::functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        Some("1.0.0"),
        None,
        None,
        build.path().to_str(),
        staging.to_str(),
        None,
        Some(zoi::pkg::types::Scope::System),
        Some("source"),
        true
    )
    .expect("setup");
    lua.load(
        r#"
zcp("f", "${usrroot}/etc/t6.conf")
zcp("g", "${usrroot}/etc/other.conf")
zchown("${usrroot}/etc/t6.conf", "nobody-such-user", "wheel")
"#
    )
    .exec()
    .expect("ops");

    let ownership = zoi::pkg::package::build::process_build_operations(
        &lua,
        "",
        build.path().to_str().expect("utf-8"),
        build.path(),
        &staging,
        true
    )
    .expect("staging must not chown");
    assert_eq!(
        ownership.get("usrroot/etc/t6.conf"),
        Some(&("nobody-such-user".to_string(), "wheel".to_string()))
    );

    let pool_dir = build.path().join("pool");
    fs::create_dir_all(&pool_dir).expect("mkdir");
    let mut pool = std::collections::BTreeMap::new();
    let mut mapping = zoi::pkg::types::ScopeMapping::default();
    zoi_package::pool::pool_files_with_owners(
        &staging,
        &pool_dir,
        &mut pool,
        &mut mapping,
        false,
        &ownership
    )
    .expect("pool");
    let owner_of = |dest: &str| {
        mapping
            .files
            .iter()
            .find(|f| f.dest == dest)
            .map(|f| (f.owner.clone(), f.group.clone()))
            .expect("mapped file")
    };
    assert_eq!(
        owner_of("${usrroot}/etc/t6.conf"),
        (
            Some("nobody-such-user".to_string()),
            Some("wheel".to_string())
        )
    );
    assert_eq!(owner_of("${usrroot}/etc/other.conf"), (None, None));
}

/// `zcp` cannot stage to `${applications}` (nothing installs from there):
/// it is refused instead of creating a directory named after it.
#[test]
fn staging_to_applications_is_refused() {
    assert!(
        zoi::pkg::package::build::resolve_staging_dest("${applications}/A.app")
            .is_err()
    );
    assert_eq!(
        zoi::pkg::package::build::resolve_staging_dest("${pkgstore}/bin/x")
            .expect("pkgstore"),
        "pkgstore/bin/x"
    );
}

/// `--platform all` expands the platforms a package declares.
#[test]
fn platform_all_expands_declared_platforms() {
    let declared = vec![
        "linux".to_string(),
        "macos-arm64".to_string(),
        "ci:windows-amd64:linux".to_string(),
    ];
    assert_eq!(
        zoi::pkg::package::build::expand_declared_platforms(&declared),
        vec!["linux-amd64", "linux-arm64", "macos-arm64", "windows-amd64"]
    );
}

/// `zoi package test` resolves the default `--platform current` to this
/// machine's platform: `SYSTEM.OS` read "current".
#[test]
fn package_test_resolves_the_current_platform() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let pkg_lua = write_recipe(
        &tmp.path().join("t8"),
        "t8",
        r#"types = { "source" },"#,
        r#"
function prepare()
  if SYSTEM.OS == "current" or SYSTEM.OS == "" then
    error("SYSTEM.OS is " .. tostring(SYSTEM.OS))
  end
end
function test() return SYSTEM.OS ~= "current" end
"#
    );
    zoi::pkg::package::test::run(&build_args(&pkg_lua, None))
        .expect("package test");
}
