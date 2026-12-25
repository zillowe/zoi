//! Integration tests for stateful shell environments and Lua integration.

use std::fs;

use mlua::Lua;
use tempfile::tempdir;
use zoi::pkg::lua::functions;

mod common;

#[test]
fn test_cmd_is_stateful_across_calls() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    let build_dir = root.join("build");
    fs::create_dir(&build_dir).expect("unwrap failed");

    let lua = Lua::new();
    functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        None,
        None,
        None,
        Some(build_dir.to_str().expect("unwrap failed")),
        None,
        None,
        None,
        None,
        true
    )
    .expect("unwrap failed");

    // Test directory persistence
    let sub_dir = build_dir.join("stateful_test");
    fs::create_dir(&sub_dir).expect("unwrap failed");

    lua.load(r#"cmd("cd stateful_test")"#)
        .exec()
        .expect("unwrap failed");

    let (stdout, _, _) = lua
        .load(r#"return cmd("pwd")"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");

    // Normalize paths for comparison (especially on Windows)
    let actual_pwd = std::path::PathBuf::from(stdout.trim());
    assert!(
        actual_pwd.ends_with("stateful_test"),
        "PWD should persist across cmd() calls. Got: {actual_pwd:?}"
    );

    // Test environment variable persistence
    let export = if cfg!(windows) {
        "$env:ZOI_STATE_TEST = 'persistent_value'"
    } else {
        "export ZOI_STATE_TEST=persistent_value"
    };
    lua.load(format!(r#"cmd("{export}")"#))
        .exec()
        .expect("unwrap failed");

    let print = common::shell_print(&common::shell_variable("ZOI_STATE_TEST"));
    let (stdout_env, _, _) = lua
        .load(format!("return cmd([[{print}]])"))
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert_eq!(
        stdout_env.trim(),
        "persistent_value",
        "Environment variables should persist across cmd() calls"
    );
}

#[test]
fn test_cmd_handles_stderr_independently() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    let build_dir = root.join("build_stderr");
    fs::create_dir(&build_dir).expect("unwrap failed");

    let lua = Lua::new();
    functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        None,
        None,
        None,
        Some(build_dir.to_str().expect("unwrap failed")),
        None,
        None,
        None,
        None,
        true
    )
    .expect("unwrap failed");

    // Call 1: Success, no stderr
    let (_, stderr1, _) = lua
        .load(r#"return cmd("echo hello")"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert!(
        stderr1.is_empty(),
        "Successful command should have empty stderr"
    );

    // Call 2: Failure, has stderr
    let (_, stderr2, exit_code2) = lua
        .load(r#"return cmd("ls /nonexistent_path_018e6e5a2e6b")"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert!(
        !stderr2.is_empty(),
        "Failing command should have non-empty stderr"
    );
    assert_ne!(
        exit_code2, 0,
        "Failing command should have non-zero exit code"
    );

    // Call 3: Success again, stderr should be cleared/empty
    let (_, stderr3, _) = lua
        .load(r#"return cmd("echo world")"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert!(
        stderr3.is_empty(),
        "Subsequent successful command should have empty stderr again. Got: \
         {stderr3:?}"
    );
}

#[test]
fn test_shell_recovers_if_killed() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    let build_dir = root.join("build_recovery");
    fs::create_dir(&build_dir).expect("unwrap failed");

    let lua = Lua::new();
    functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        None,
        None,
        None,
        Some(build_dir.to_str().expect("unwrap failed")),
        None,
        None,
        None,
        None,
        true
    )
    .expect("unwrap failed");

    // Call 1: Works
    lua.load(r#"cmd("echo alive")"#)
        .exec()
        .expect("unwrap failed");

    // Call 2: Kill the shell. Its exit status is the command's result.
    let _ = lua.load(r#"cmd("exit 0")"#).exec();

    // Call 3: Should auto-respawn and work again
    let (stdout, _, _) = lua
        .load(r#"return cmd("echo back_from_the_dead")"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert_eq!(
        stdout.trim(),
        "back_from_the_dead",
        "Shell should auto-respawn if killed"
    );
}

#[test]
fn test_cmd_quiet_options_and_dynamic_toggle() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    let build_dir = root.join("build_quiet");
    fs::create_dir(&build_dir).expect("unwrap failed");

    let lua = Lua::new();
    functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        None,
        None,
        None,
        Some(build_dir.to_str().expect("unwrap failed")),
        None,
        None,
        None,
        None,
        false // Start not quiet
    )
    .expect("unwrap failed");

    // Dynamic set_quiet in Lua
    lua.load(r"set_quiet(true)")
        .exec()
        .expect("set_quiet(true) should succeed");

    let (stdout, _, _) = lua
        .load(r#"return cmd("echo silenced")"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert_eq!(stdout.trim(), "silenced");

    // Override per-command with table option or boolean
    let (stdout2, _, _) = lua
        .load(r#"return cmd("echo override_table", { quiet = true })"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert_eq!(stdout2.trim(), "override_table");

    let (stdout3, _, _) = lua
        .load(r#"return cmd("echo override_bool", false)"#)
        .eval::<(String, String, i32)>()
        .expect("unwrap failed");
    assert_eq!(stdout3.trim(), "override_bool");

    // Dynamic set_quiet to false
    lua.load(r"set_quiet(false)")
        .exec()
        .expect("set_quiet(false) should succeed");
}

#[test]
fn test_package_metadata_quiet_stage_resolution() {
    use std::collections::HashMap;

    use zoi_core::types::{Package, QuietOption};

    // 1. None
    let pkg_default = Package::default();
    assert!(!pkg_default.is_stage_quiet("build", false));
    assert!(pkg_default.is_stage_quiet("build", true));

    // 2. Boolean true
    let pkg_bool = Package {
        quiet: Some(QuietOption::Boolean(true)),
        ..Default::default()
    };
    assert!(pkg_bool.is_stage_quiet("build", false));
    assert!(pkg_bool.is_stage_quiet("prepare", false));
    assert!(pkg_bool.is_stage_quiet("package", false));

    // 3. List
    let pkg_list = Package {
        quiet: Some(QuietOption::List(vec!["build".into(), "prepare".into()])),
        ..Default::default()
    };
    assert!(pkg_list.is_stage_quiet("build", false));
    assert!(pkg_list.is_stage_quiet("prepare", false));
    assert!(!pkg_list.is_stage_quiet("package", false));

    // 4. Map
    let mut map = HashMap::new();
    map.insert("build".to_string(), true);
    map.insert("prepare".to_string(), false);
    let pkg_map = Package {
        quiet: Some(QuietOption::Map(map)),
        ..Default::default()
    };
    assert!(pkg_map.is_stage_quiet("build", false));
    assert!(!pkg_map.is_stage_quiet("prepare", false));
    assert!(!pkg_map.is_stage_quiet("package", false));
}

/// A Lua environment whose `cmd` runs in `<tmp>/build`, with a staging
/// directory at `<tmp>/staging`.
fn shell_env(tmp: &std::path::Path) -> Lua {
    let build_dir = tmp.join("build");
    let staging_dir = tmp.join("staging");
    fs::create_dir(&build_dir).expect("build dir");
    fs::create_dir(&staging_dir).expect("staging dir");
    let lua = Lua::new();
    functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        None,
        None,
        None,
        Some(build_dir.to_str().expect("utf-8 path")),
        Some(staging_dir.to_str().expect("utf-8 path")),
        None,
        None,
        None,
        true
    )
    .expect("lua environment");
    lua
}

/// On Windows the session waited forever for the end of a command of
/// several lines, which every checked one was.
#[test]
fn commands_of_several_lines_end() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let lua = shell_env(tmp.path());

    for options in ["{}", "{ check = true }", "{ env = { NAME = 'x' } }"] {
        let (out, _, code) = lua
            .load(format!(r#"return cmd("echo one\necho two", {options})"#))
            .eval::<(String, String, i32)>()
            .expect("cmd");
        assert_eq!(out.lines().collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(code, 0, "{options}");
    }
}

/// A command that is no valid script, or throws, fails and leaves the
/// session usable.
#[test]
#[cfg(windows)]
fn commands_powershell_cannot_finish_fail() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let lua = shell_env(tmp.path());

    for command in ["if (", "throw 'x'", "Get-Item missing"] {
        let (_, stderr, code) = lua
            .load(format!("return cmd([[{command}]])"))
            .eval::<(String, String, i32)>()
            .expect("cmd");
        assert_eq!(code, 1, "{command}");
        assert!(!stderr.is_empty(), "{command}");
        lua.load(format!("cmd([[{command}]], {{ check = true }})"))
            .exec()
            .expect_err("a failing checked command must raise");
    }
    let out = lua
        .load(r#"return cmd("echo ok", { check = true })"#)
        .eval::<String>()
        .expect("cmd");
    assert_eq!(out, "ok");
}

#[test]
#[cfg(unix)]
fn checked_cmd_stops_at_the_first_failure_and_raises() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let lua = shell_env(tmp.path());

    let err = lua
        .load(
            r#"cmd("echo before > log; false; echo after >> log",
                { check = true })"#
        )
        .exec()
        .expect_err("a failing checked command must raise");
    assert!(err.to_string().contains("exit code 1"), "{err}");
    let log = fs::read_to_string(tmp.path().join("build/log")).expect("log");
    assert_eq!(log, "before\n", "set -e must stop at the failing line");

    // The session survives a failed checked command.
    let out = lua
        .load(r#"return cmd("echo ok", { check = true })"#)
        .eval::<String>()
        .expect("checked command");
    assert_eq!(out, "ok");
}

#[test]
#[cfg(unix)]
fn a_failed_quiet_command_shows_the_end_of_its_output() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let lua = shell_env(tmp.path());

    let err = lua
        .load(
            r#"cmd("seq -f 'line-%g.' 150; echo oops >&2; false",
                { check = true, quiet = true })"#
        )
        .exec()
        .expect_err("a failing checked command must raise")
        .to_string();
    assert!(err.contains("exit code 1"), "{err}");
    assert!(err.contains("line-150."), "the end is shown: {err}");
    assert!(err.contains("line-51."), "the last 100 lines: {err}");
    assert!(!err.contains("line-50."), "the start is not: {err}");

    // Output that was already printed is not repeated.
    let err = lua
        .load(r#"cmd("echo shown; false", { check = true, quiet = false })"#)
        .exec()
        .expect_err("a failing checked command must raise")
        .to_string();
    assert!(!err.contains("shown"), "{err}");
}

#[test]
#[cfg(unix)]
fn cmd_env_applies_to_one_call_only() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let lua = shell_env(tmp.path());

    let out = lua
        .load(
            r#"return cmd("echo $VER-$(sh -c 'echo $VER')",
                { env = { VER = "1.2.3" } })"#
        )
        .eval::<String>()
        .expect("cmd with env");
    assert_eq!(
        out, "1.2.3-1.2.3",
        "env must be exported to child processes"
    );

    let out = lua
        .load(r#"return cmd("echo ${VER:-unset}")"#)
        .eval::<String>()
        .expect("cmd");
    assert_eq!(out, "unset", "env must not leak into later calls");

    assert!(
        lua.load(r#"cmd("true", { env = { ["BAD-NAME"] = "x" } })"#)
            .exec()
            .is_err(),
        "invalid variable names must be refused"
    );
}

#[test]
#[cfg(unix)]
fn cmd_root_is_the_staging_root_and_not_exported() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let lua = shell_env(tmp.path());

    let out = lua
        .load(r#"return cmd("echo $ROOT; sh -c 'echo ${ROOT:-unset}'")"#)
        .eval::<String>()
        .expect("cmd");
    let root = tmp.path().join("staging/usrroot");
    let expected = format!("{}\nunset", root.display());
    assert_eq!(out, expected);
}

#[test]
#[cfg(unix)]
fn a_command_that_ends_the_shell_runs_once() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let lua = shell_env(tmp.path());

    let code = lua
        .load(
            r#"local _, _, code = cmd("echo run >> runs; exit 3")
            return code"#
        )
        .eval::<i32>()
        .expect("cmd");
    assert_eq!(code, 3, "the shell's exit status is the command's result");
    let runs = fs::read_to_string(tmp.path().join("build/runs")).expect("runs");
    assert_eq!(runs, "run\n", "the command must not be run again");

    let err = lua
        .load(r#"cmd("exit 4", { check = true })"#)
        .exec()
        .expect_err("checked exit must raise");
    assert!(err.to_string().contains("exit code 4"), "{err}");
}

#[test]
#[cfg(unix)]
fn package_code_never_sees_secret_environment_variables() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_TEST_SIGNING_TOKEN", "do-not-leak");
    ctx.set_env_var("GPG_PRIVATE_KEY", "do-not-leak");
    ctx.set_env_var("ZOI_TEST_PLAIN", "visible");
    let lua = shell_env(tmp.path());

    let out = lua
        .load(
            r#"return cmd("echo ${ZOI_TEST_SIGNING_TOKEN:-unset} "
                .. "${GPG_PRIVATE_KEY:-unset} ${ZOI_TEST_PLAIN:-unset}")"#
        )
        .eval::<String>()
        .expect("cmd");
    assert_eq!(out, "unset unset visible");

    // Luau, which Zoi embeds, gives package code no other way to the
    // environment: no `os.getenv`, `os.execute` or `io` library.
    let has_env_access = lua
        .load(r"return os.getenv ~= nil or os.execute ~= nil or io ~= nil")
        .eval::<bool>()
        .expect("lua");
    assert!(!has_env_access, "package code must only reach the shell");
}

#[test]
fn a_command_that_reads_stdin_does_not_hang_the_session() {
    use std::sync::mpsc;
    use std::time::Duration;

    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    // The session read its script from stdin. A command that also reads
    // stdin used to swallow the line that reports the command's end, and
    // the build waited forever; run it on a thread so a regression fails
    // the test instead of hanging it.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let lua = shell_env(&root);
        // `sort` is a program on Windows too, and there `cat` is not.
        let read = lua
            .load(if cfg!(windows) {
                r#"return cmd("sort.exe", { check = true })"#
            } else {
                r#"return cmd("wc -c", { check = true })"#
            })
            .eval::<String>()
            .map_err(|e| e.to_string());
        let after = lua
            .load(if cfg!(windows) {
                r#"return cmd("sort.exe; echo after", { check = true })"#
            } else {
                r#"return cmd("cat; echo after", { check = true })"#
            })
            .eval::<String>()
            .map_err(|e| e.to_string());
        let _ = tx.send((read, after));
    });

    let (read, after) = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("a command reading stdin must not hang the session");
    assert_eq!(
        read.expect("a program that reads stdin").trim(),
        if cfg!(windows) { "" } else { "0" },
        "commands must read an empty stdin"
    );
    assert_eq!(after.expect("a second one"), "after");
}
