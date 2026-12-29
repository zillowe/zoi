//! Regression tests for `zoi package build` and `bundle`: the build type the
//! two stages use, which local files a bundle takes, how often `prepare()` and
//! `build()` run, what is recorded with `zchown` and `zsetcap`, output
//! directories, and that a build can be repeated.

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
        offline_build: false,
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
        "pkg-1.0.0-1-linux-amd64.zbundle"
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

    let attributes = zoi::pkg::package::build::process_build_operations(
        &lua,
        "",
        build.path().to_str().expect("utf-8"),
        build.path(),
        &staging,
        true
    )
    .expect("staging must not chown");
    assert_eq!(
        attributes.owners.get("usrroot/etc/t6.conf"),
        Some(&("nobody-such-user".to_string(), "wheel".to_string()))
    );

    let pool_dir = build.path().join("pool");
    fs::create_dir_all(&pool_dir).expect("mkdir");
    let mut pool = std::collections::BTreeMap::new();
    let mut mapping = zoi::pkg::types::ScopeMapping::default();
    zoi_package::pool::pool_files_with(
        &staging,
        &pool_dir,
        &mut pool,
        &mut mapping,
        &zoi_package::pool::PoolOptions {
            fakeroot: false,
            attributes: &attributes,
            latest_mtime: None
        }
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

/// Stages what `code` records for the system scope, from `build` into
/// `build/staging`.
#[cfg(unix)]
fn stage(build: &Path, code: &str) -> Result<PathBuf, String> {
    let staging = build.join("staging");
    let _ = fs::remove_dir_all(&staging);
    let lua = mlua::Lua::new();
    zoi::pkg::lua::functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        Some("1.0.0"),
        None,
        None,
        build.to_str(),
        staging.to_str(),
        None,
        Some(zoi::pkg::types::Scope::System),
        Some("source"),
        true
    )
    .expect("setup");
    let pkg = lua.create_table().expect("table");
    pkg.set("name", "demo").expect("name");
    lua.globals().set("PKG", pkg).expect("PKG");
    lua.load(code).exec().expect("operations");
    zoi::pkg::package::build::process_build_operations(
        &lua,
        "",
        build.to_str().expect("utf-8"),
        build,
        &staging,
        true
    )
    .map(|_| staging)
    .map_err(|e| e.to_string())
}

/// Of a license, document, page or completion that is a link, the content is
/// installed under the name asked for: the link would lead nowhere in the
/// package.
#[cfg(unix)]
#[test]
fn links_are_staged_as_what_they_lead_to() {
    use std::os::unix::fs::symlink;

    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let build = tmp.path().join("build");
    let src = build.join("src");
    fs::create_dir_all(src.join("LICENSES")).expect("mkdir");
    fs::write(src.join("LICENSES/LGPL.txt"), "lgpl").expect("write");
    symlink("LICENSES/LGPL.txt", src.join("COPYING")).expect("symlink");
    // A link to a link, and an absolute one.
    symlink("COPYING", src.join("LICENSE")).expect("symlink");
    symlink(src.join("COPYING"), src.join("README")).expect("symlink");

    let staging = stage(
        &build,
        r#"
zlicense("src/COPYING")
zlicense("src/LICENSE", "LICENSE.demo")
zdoc("src/README")
zman("src/LICENSE", "7")
zshell("src/COPYING", "bash")
zcp("src/COPYING", "${usrroot}/copy")
"#
    )
    .expect("staged");
    for path in [
        "usrroot/usr/share/licenses/demo/COPYING",
        "usrroot/usr/share/licenses/demo/LICENSE.demo",
        "usrroot/usr/share/doc/demo/README",
        "usrroot/usr/share/man/man7/LICENSE",
        "pkgstore/shell/bash/COPYING"
    ] {
        let path = staging.join(path);
        assert!(!path.is_symlink(), "{}", path.display());
        assert_eq!(fs::read_to_string(&path).expect("read"), "lgpl");
    }
    // `zcp` copies a link as it is.
    assert_eq!(
        fs::read_link(staging.join("usrroot/copy")).expect("a link"),
        Path::new("LICENSES/LGPL.txt")
    );
}

/// A link that leads nowhere, or to a file of the computer the package is
/// built on, fails the build and says so.
#[cfg(unix)]
#[test]
fn links_out_of_the_source_are_refused() {
    use std::os::unix::fs::symlink;

    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let build = tmp.path().join("build");
    fs::create_dir_all(build.join("src")).expect("mkdir");
    fs::write(tmp.path().join("secret"), "secret").expect("write");
    let secret = tmp.path().join("secret");
    symlink("LICENSES/gone.txt", build.join("src/GONE")).expect("symlink");
    symlink("LOOP", build.join("src/LOOP")).expect("symlink");
    symlink("../../secret", build.join("src/UP")).expect("symlink");
    symlink(&secret, build.join("src/ABSOLUTE")).expect("symlink");
    symlink("UP", build.join("src/TWICE")).expect("symlink");

    for (by, more) in [
        ("zlicense", ""),
        ("zdoc", ""),
        ("zman", ""),
        ("zshell", r#", "zsh""#)
    ] {
        for (file, why) in [
            (
                "GONE",
                "is a link to 'LICENSES/gone.txt', which does not exist"
            ),
            ("LOOP", "which cannot be followed"),
            ("UP", "which is out of the source directory"),
            ("ABSOLUTE", "which is out of the source directory"),
            ("TWICE", "which is out of the source directory")
        ] {
            let error = stage(&build, &format!(r#"{by}("src/{file}"{more})"#))
                .expect_err("refused");
            assert!(error.starts_with(&format!("{by}: ")), "{error}");
            assert!(error.contains(why), "{error}");
        }
    }
}

/// In a directory of licenses, links that also work in the package stay
/// links, and the others are followed.
#[cfg(unix)]
#[test]
fn a_directory_of_licenses_has_no_dangling_links() {
    use std::os::unix::fs::symlink;

    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let build = tmp.path().join("build");
    let dir = build.join("src/LICENSES");
    fs::create_dir_all(dir.join("old")).expect("mkdir");
    fs::write(build.join("src/COPYING"), "gpl").expect("write");
    fs::write(dir.join("MIT.txt"), "mit").expect("write");
    symlink("../MIT.txt", dir.join("old/MIT")).expect("symlink");
    symlink("../COPYING", dir.join("GPL.txt")).expect("symlink");
    // Leaves the directory, by its name, and comes back to it.
    symlink("../LICENSES/MIT.txt", dir.join("X11.txt")).expect("symlink");

    let staging = stage(&build, r#"zlicense("src/LICENSES")"#).expect("staged");
    let there = staging.join("usrroot/usr/share/licenses/demo/LICENSES");
    assert!(there.join("old/MIT").is_symlink());
    for (file, text) in
        [("old/MIT", "mit"), ("GPL.txt", "gpl"), ("X11.txt", "mit")]
    {
        let text_there = fs::read_to_string(there.join(file)).expect("read");
        assert_eq!(text_there, text, "{file}");
    }
    assert!(!there.join("GPL.txt").is_symlink());
    assert!(!there.join("X11.txt").is_symlink());

    symlink("missing", dir.join("GONE")).expect("symlink");
    let error =
        stage(&build, r#"zlicense("src/LICENSES")"#).expect_err("refused");
    assert!(error.contains("which does not exist"), "{error}");
    // Documentation may link to what other packages install.
    stage(&build, r#"zdoc("src/LICENSES")"#).expect("staged");
    fs::remove_file(dir.join("GONE")).expect("remove");
    symlink("..", dir.join("UP")).expect("symlink");
    let error =
        stage(&build, r#"zlicense("src/LICENSES")"#).expect_err("refused");
    assert!(error.contains("is a link to a directory out of"), "{error}");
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

/// A file `zcp` cannot copy fails the build: it used to be left out of the
/// package without a word.
#[cfg(unix)]
#[test]
fn an_unreadable_file_in_a_copied_directory_fails_the_build() {
    use std::os::unix::fs::PermissionsExt;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = tmp.path().join("t9");
    let pkg_lua = write_recipe(
        &dir,
        "t9",
        r#"types = { "source" },"#,
        r#"
function prepare()
  cmd("mkdir tree && echo a > tree/a && echo b > tree/b && chmod 0 tree/b",
      { check = true })
end
function package() zcp("tree", "${pkgstore}/tree") end"#
    );
    // Root reads it anyway.
    let probe = tmp.path().join("probe");
    fs::write(&probe, "x").expect("probe");
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o0))
        .expect("chmod");
    if fs::read(&probe).is_ok() {
        println!("Skipping: running as root");
        return;
    }
    let mut args = build_args(&pkg_lua, Some(tmp.path().join("out")));
    args.no_zsa = true;
    assert!(zoi::cmd::package::build::run(args).is_err());
}

/// Every platform is built from a bundle with its own sources, and
/// `--keep-zsa` keeps each of them.
#[test]
fn every_platform_gets_its_own_bundle() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let pkg_lua = write_recipe(
        &tmp.path().join("t10"),
        "t10",
        r#"types = { "source" },"#,
        r#"
function prepare()
  cmd("echo " .. SYSTEM.ARCH .. " > arch.txt", { check = true })
end
function package()
  local arch = cmd("cat arch.txt", { check = true })
  if arch ~= SYSTEM.ARCH then error("prepared for " .. arch) end
  zcp("arch.txt", "${pkgstore}/arch.txt")
end"#
    );
    let out = tmp.path().join("out");
    let mut args = build_args(&pkg_lua, Some(out.clone()));
    args.platform = vec!["linux-amd64".to_string(), "linux-arm64".to_string()];
    args.keep_zsa = true;
    zoi::cmd::package::build::run(args).expect("build both platforms");
    for platform in ["linux-amd64", "linux-arm64"] {
        for extension in ["zpa", "zsa"] {
            let name = format!("t10-2.5.0-1-{platform}.{extension}");
            assert!(out.join(&name).exists(), "{name}");
        }
    }
}

/// The detached signature of the archive a build replaces is removed: it
/// does not match the new one.
#[test]
fn an_unsigned_rebuild_removes_the_old_signature() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = tmp.path().join("t11");
    let pkg_lua = write_recipe(
        &dir,
        "t11",
        r#"types = { "source" },"#,
        r#"function package() zcp("asset.txt", "${pkgstore}/asset.txt") end"#
    );
    fs::write(dir.join("asset.txt"), "asset").expect("asset");
    let out = tmp.path().join("out");
    fs::create_dir_all(&out).expect("mkdir out");
    let archive = out.join(format!("t11-2.5.0-1-{}.zpa", platform()));
    let signature = PathBuf::from(format!("{}.sig", archive.display()));
    fs::write(&signature, "old").expect("old signature");
    zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out)))
        .expect("build");
    assert!(archive.exists());
    assert!(!signature.exists());
}

/// A backslash is an ordinary character in a Unix file name (systemd units
/// have them), not a path separator.
#[cfg(unix)]
#[test]
fn backslashes_in_file_names_are_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = tmp.path().join("t12");
    let pkg_lua = write_recipe(
        &dir,
        "t12",
        r#"types = { "source" },"#,
        r#"function package() zcp("units", "${pkgstore}/units") end"#
    );
    let unit = r"dev-disk-by\x2dlabel-swap.swap";
    fs::create_dir_all(dir.join("units")).expect("mkdir units");
    fs::write(dir.join("units").join(unit), "[Swap]").expect("unit");
    let out = tmp.path().join("out");
    zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out.clone())))
        .expect("build");
    let archive = out.join(format!("t12-2.5.0-1-{}.zpa", platform()));
    let files = listed_files(&archive);
    assert!(
        files.contains(&format!("${{pkgstore}}/units/{unit}")),
        "{files}"
    );
}

/// The pooled `manifest.json` of `archive`.
fn read_manifest(archive: &Path) -> serde_json::Value {
    let file = fs::File::open(archive).expect("open the archive");
    let mut archive = tar::Archive::new(
        zstd::stream::read::Decoder::new(file).expect("zstd")
    );
    let entry = archive
        .entries()
        .expect("entries")
        .map(|entry| entry.expect("entry"))
        .find(|entry| {
            entry
                .path()
                .is_ok_and(|path| path == Path::new("manifest.json"))
        })
        .expect("manifest.json");
    serde_json::from_reader(entry).expect("manifest")
}

/// The files of the whole package that the manifest `manifest` maps in
/// `scope`.
fn mapped_files(
    manifest: &serde_json::Value,
    scope: &str
) -> Vec<serde_json::Value> {
    manifest
        .get("mappings")
        .and_then(|mappings| mappings.get(""))
        .and_then(|mapping| mapping.get("scopes"))
        .and_then(|scopes| scopes.get(scope))
        .and_then(|mapping| mapping.get("files"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Building twice gives the same archive, byte for byte: neither the time,
/// nor the order the file system lists files in, nor the name of a temporary
/// directory gets into it.
#[cfg(unix)]
#[test]
fn building_twice_gives_the_same_archive() {
    /// 1 January 2023, the date of the newest source.
    const SOURCES: u64 = 1_672_531_200;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    ctx.remove_env_var("SOURCE_DATE_EPOCH");
    let pkg_lua = write_recipe(
        &tmp.path().join("t12"),
        "t12",
        r#"types = { "source" }, scopes = { "user", "system" },"#,
        r#"
function prepare()
  cmd("echo a > old.c && touch -d 2020-01-01T00:00:00Z old.c", { check = true })
  cmd("echo b > new.c && touch -d 2023-01-01T00:00:00Z new.c", { check = true })
end
function build()
  cmd("mkdir -p out && pwd > out/where", { check = true })
  cmd("echo $SOURCE_DATE_EPOCH > out/date", { check = true })
  cmd("for i in 9 3 7 1 5; do echo $i > out/file$i; done", { check = true })
end
function package()
  zcp("out", "${pkgstore}/share")
  zln("file1", "${pkgstore}/share/link")
  cmd("mkdir -p $STAGING_DIR/usrroot/etc && pwd > $STAGING_DIR/usrroot/etc/x",
      { check = true })
end"#
    );
    let name = format!("t12-2.5.0-1-{}.zpa", platform());
    for no_zsa in [false, true] {
        let mut archives = Vec::new();
        for run in ["first", "second"] {
            let out = tmp.path().join(format!("{run}-{no_zsa}"));
            let mut args = build_args(&pkg_lua, Some(out.clone()));
            args.no_zsa = no_zsa;
            zoi::cmd::package::build::run(args).expect("build");
            archives.push(out.join(&name));
            // Archives record whole seconds.
            std::thread::sleep(std::time::Duration::from_millis(1100));
        }
        let [first, second] = archives.as_slice() else {
            panic!("two archives");
        };
        assert_eq!(
            read_manifest(first),
            read_manifest(second),
            "no_zsa: {no_zsa}"
        );
        assert!(
            fs::read(first).expect("first")
                == fs::read(second).expect("second"),
            "the archives differ (no_zsa: {no_zsa})"
        );

        let manifest = read_manifest(first);
        assert_eq!(
            manifest
                .get("source_date_epoch")
                .and_then(serde_json::Value::as_u64),
            Some(SOURCES)
        );
        let files = mapped_files(&manifest, "system");
        assert_eq!(files.len(), 8, "{files:?}");
        for file in &files {
            assert_eq!(
                file.get("mtime").and_then(serde_json::Value::as_u64),
                Some(SOURCES),
                "{file}"
            );
        }
    }

    // The user's date wins.
    ctx.set_env_var("SOURCE_DATE_EPOCH", "1600000000");
    let out = tmp.path().join("dated");
    zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out.clone())))
        .expect("build");
    assert_eq!(
        read_manifest(&out.join(&name))
            .get("source_date_epoch")
            .and_then(serde_json::Value::as_u64),
        Some(1_600_000_000)
    );
    ctx.set_env_var("SOURCE_DATE_EPOCH", "yesterday");
    assert!(
        zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out))).is_err()
    );
}

/// Scopes that stage the same files share the work, and one that stages
/// others keeps its own.
#[test]
fn every_scope_gets_the_files_it_stages() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = tmp.path().join("t13");
    let pkg_lua = write_recipe(
        &dir,
        "t13",
        r#"types = { "source" }, scopes = { "user", "system", "project" },"#,
        r#"
function package()
  zcp("tool", "${pkgstore}/bin/tool")
  if ZOI.scope == "system" then
    zcp("tool.conf", "${usrroot}/etc/tool.conf")
  end
end"#
    );
    fs::write(dir.join("tool"), "tool").expect("tool");
    fs::write(dir.join("tool.conf"), "conf").expect("tool.conf");
    let out = tmp.path().join("out");
    zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out.clone())))
        .expect("build");
    let manifest =
        read_manifest(&out.join(format!("t13-2.5.0-1-{}.zpa", platform())));
    let dests = |scope: &str| {
        mapped_files(&manifest, scope)
            .iter()
            .filter_map(|file| file.get("dest")?.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    };
    assert_eq!(dests("user"), ["${pkgstore}/bin/tool"]);
    assert_eq!(dests("project"), dests("user"));
    assert_eq!(
        dests("system"),
        ["${pkgstore}/bin/tool", "${usrroot}/etc/tool.conf"]
    );
}

/// `zsetcap` records capabilities for the installer, and refuses what the
/// kernel could not keep.
#[test]
fn zsetcap_is_recorded_and_checked() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let build = |name: &str, call: &str| {
        let dir = tmp.path().join(name);
        let pkg_lua = write_recipe(
            &dir,
            name,
            r#"types = { "source" }, scopes = { "system" },"#,
            &format!(
                r#"
function package()
  zcp("ping", "${{usrroot}}/usr/bin/ping")
  zln("ping", "${{usrroot}}/usr/bin/ping6")
  {call}
end"#
            )
        );
        fs::write(dir.join("ping"), "ping").expect("ping");
        let out = dir.join("out");
        zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out.clone())))
            .map(|()| {
                let archive =
                    out.join(format!("{name}-2.5.0-1-{}.zpa", platform()));
                mapped_files(&read_manifest(&archive), "system")
            })
    };

    let files = build(
        "t14",
        r#"zsetcap("${usrroot}/usr/bin/ping", "CAP_NET_RAW+ep")"#
    )
    .expect("build");
    let recorded: Vec<_> = files
        .iter()
        .map(|file| file.get("capabilities").and_then(|c| c.as_str()))
        .collect();
    assert_eq!(recorded, [Some("cap_net_raw=ep")]);

    // Archives without them stay as they were.
    let files = build("t15", "").expect("build");
    assert!(files.iter().all(|file| file.get("capabilities").is_none()));

    for (name, call) in [
        (
            "t16",
            r#"zsetcap("${usrroot}/usr/bin/ping", "cap_ping=ep")"#
        ),
        ("t17", r#"zsetcap("${usrroot}/usr/bin", "cap_net_raw=ep")"#),
        (
            "t18",
            r#"zsetcap("${usrroot}/usr/bin/ping6", "cap_net_raw=ep")"#
        ),
        (
            "t19",
            r#"zsetcap("${usrroot}/usr/bin/none", "cap_net_raw=ep")"#
        )
    ] {
        assert!(build(name, call).is_err(), "{call}");
    }
}

/// `zoi package lint` on an archive as built, from its command line to the
/// verdict a registry's CI goes by.
#[test]
fn a_built_archive_is_linted() {
    use clap::Parser;
    use zoi::cmd::package::lint::{LintCommand, check};

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = tmp.path().join("t20");
    let pkg_lua = write_recipe(
        &dir,
        "t20",
        r#"types = { "source" }, scopes = { "system" },"#,
        r#"
function package()
  zcp("tool.la", "${usrroot}/usr/lib/libtool.la")
  zcp("tool.la", "${usrroot}/usr/share/licenses/t20/LICENSE")
end"#
    );
    fs::write(dir.join("tool.la"), "x").expect("tool.la");
    let out = tmp.path().join("out");
    zoi::cmd::package::build::run(build_args(&pkg_lua, Some(out.clone())))
        .expect("build");
    let archive = out.join(format!("t20-2.5.0-1-{}.zpa", platform()));
    let archive = archive.to_str().expect("UTF-8");
    let recipe = pkg_lua.to_str().expect("UTF-8");
    let passes = |options: &[&str]| {
        let mut args = vec!["lint", archive, "--recipe", recipe];
        args.extend(options);
        check(&LintCommand::try_parse_from(args).expect("arguments"))
            .expect("lint")
    };
    // The libtool archive is a warning.
    assert!(passes(&[]));
    assert!(!passes(&["--strict"]));
    assert!(passes(&["--strict", "--ignore", "libtool-archive"]));

    let missing = out.join("missing.zpa");
    assert!(
        check(
            &LintCommand::try_parse_from([
                "lint",
                missing.to_str().expect("UTF-8")
            ])
            .expect("arguments")
        )
        .is_err()
    );
}
