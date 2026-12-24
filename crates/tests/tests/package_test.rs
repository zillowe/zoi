//! Integration tests for `zoi package test`: `test()` sees the files
//! `package()` stages with zcp, zln and zchmod.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;

mod common;

fn write_pkg(root: &Path, test_body: &str) -> PathBuf {
    let pkg_dir = root.join("staged-pkg");
    fs::create_dir_all(&pkg_dir).expect("failed to create package dir");
    fs::write(pkg_dir.join("hello.sh"), "#!/bin/sh\necho hello\n")
        .expect("failed to write asset");

    let lua_code = format!(
        r#"
metadata({{
    name = "staged-pkg",
    repo = "test",
    version = "1.0.0",
    description = "Test package",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
    bins = {{ "hello" }}
}})

function package()
    zcp("${{pkgluadir}}/hello.sh", "${{pkgstore}}/lib/hello.sh")
    zchmod("${{pkgstore}}/lib/hello.sh", "0755")
    zln("../lib/hello.sh", "${{pkgstore}}/bin/hello")
end

function test()
{test_body}
end
"#
    );
    let pkg_lua = pkg_dir.join("staged-pkg.pkg.lua");
    fs::write(&pkg_lua, lua_code).expect("failed to write pkg.lua");
    pkg_lua
}

fn test_args(package_file: PathBuf) -> zoi::cmd::package::build::BuildCommand {
    zoi::cmd::package::build::BuildCommand {
        package_file,
        verbose: false,
        r#type: Some("source".to_string()),
        platform: vec!["current".to_string()],
        sub: None,
        sign: None,
        sign_mode: zoi::cmd::package::build::SignModeArg::Embed,
        test: false,
        output_dir: None,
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

#[test]
fn test_package_test_sees_staged_files() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_lua = write_pkg(
        &root,
        r#"
    cmd([[
        test -x "$PKGSTORE_DIR/lib/hello.sh"
        test -L "$PKGSTORE_DIR/bin/hello"
        test "$("$PKGSTORE_DIR/bin/hello")" = hello
    ]], { check = true, env = { PKGSTORE_DIR = LOCATION.PKGSTORE } })
    return true
"#
    );

    zoi::pkg::package::test::run(&test_args(pkg_lua))
        .expect("test() should see the files package() staged");
}

#[test]
fn test_package_test_fails_on_a_missing_staged_file() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_lua = write_pkg(
        &root,
        r#"
    return UTILS.FS.exists(LOCATION.PKGSTORE .. "/bin/missing")
"#
    );

    assert!(
        zoi::pkg::package::test::run(&test_args(pkg_lua)).is_err(),
        "a file package() did not stage must fail test()"
    );
}

#[test]
fn test_package_test_runs_build_before_package() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_dir = root.join("built-pkg");
    fs::create_dir_all(&pkg_dir).expect("failed to create package dir");
    let pkg_lua = pkg_dir.join("built-pkg.pkg.lua");
    fs::write(
        &pkg_lua,
        r#"
metadata({
    name = "built-pkg",
    repo = "test",
    version = "1.0.0",
    description = "Test package",
    maintainer = { name = "test", email = "test@example.com" },
    types = { "source" }
})

function build()
    cmd([[printf built > out.txt]], { check = true })
end

function package()
    zcp("out.txt", "${pkgstore}/out.txt")
end

function test()
    cmd([[test "$(cat "$PKGSTORE_DIR/out.txt")" = built]],
        { check = true, env = { PKGSTORE_DIR = LOCATION.PKGSTORE } })
    return true
end
"#
    )
    .expect("failed to write pkg.lua");

    zoi::pkg::package::test::run(&test_args(pkg_lua))
        .expect("package() should stage what build() produced");
}

/// A recipe whose `build()` counts its runs in `counter` and whose `test()`
/// checks the staged file with `test_body`.
fn write_counting_pkg(root: &Path, counter: &Path, test_body: &str) -> PathBuf {
    let pkg_dir = root.join("counted-pkg");
    fs::create_dir_all(&pkg_dir).expect("failed to create package dir");
    let pkg_lua = pkg_dir.join("counted-pkg.pkg.lua");
    fs::write(
        &pkg_lua,
        format!(
            r#"
metadata({{
    name = "counted-pkg",
    repo = "test",
    version = "1.0.0",
    description = "Test package",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }}
}})

function build()
    cmd([[echo run >> "$COUNTER"; printf built > out.txt]],
        {{ check = true, env = {{ COUNTER = "{counter}" }} }})
end

function package()
    zcp("out.txt", "${{pkgstore}}/out.txt")
end

function test()
{test_body}
end
"#,
            counter = counter.display()
        )
    )
    .expect("failed to write pkg.lua");
    pkg_lua
}

#[test]
fn build_with_test_builds_once_and_tests_the_staged_files() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let counter = root.join("build-runs");
    let pkg_lua = write_counting_pkg(
        &root,
        &counter,
        r#"
    cmd([[test "$(cat "$PKGSTORE_DIR/out.txt")" = built]],
        { check = true, env = { PKGSTORE_DIR = LOCATION.PKGSTORE } })
    return true
"#
    );

    let mut args = test_args(pkg_lua);
    args.test = true;
    let out = root.join("out");
    fs::create_dir_all(&out).expect("create output dir");
    args.output_dir = Some(out);
    zoi::cmd::package::build::run(args).expect("build with --test");

    // Tests run inside the build, not in a separate build first.
    let runs = fs::read_to_string(&counter).expect("build() ran");
    assert_eq!(runs.lines().count(), 1, "build() ran {runs:?}");
}

#[test]
fn build_with_test_fails_when_test_fails() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_lua =
        write_counting_pkg(&root, &root.join("build-runs"), "    return false");

    let mut args = test_args(pkg_lua);
    args.test = true;
    let out = root.join("out");
    fs::create_dir_all(&out).expect("create output dir");
    args.output_dir = Some(out);
    assert!(
        zoi::cmd::package::build::run(args).is_err(),
        "a failing test() must fail the build"
    );
}
