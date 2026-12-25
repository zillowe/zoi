//! Integration tests for project task execution and runner logic.

use std::fs;

use tempfile::tempdir;
use zoi::project::{config, runner};

mod common;

#[test]
fn test_task_runner_sequential_dependencies() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);

    let lua = r#"
project({ name = "test-task-deps" })
tasks({
    { cmd = "first", run = 'echo "1" > first.txt' },
    { cmd = "second", run = 'echo "2" > second.txt', depends_on = {"first"} },
})
"#;
    fs::write(root.join("zoi.lua"), lua).expect("unwrap failed");

    let cfg = config::load().expect("unwrap failed");
    runner::run(Some("second"), &[], &cfg).expect("unwrap failed");

    assert!(
        root.join("first.txt").exists(),
        "First task should have run"
    );
    assert!(
        root.join("second.txt").exists(),
        "Second task should have run"
    );
}

#[test]
fn test_task_runner_caching() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);

    let lua = r#"
project({ name = "test-task-caching" })
tasks({
    { cmd = "cached-task", run = 'echo "running" >> output.txt', cache_files = {"input.txt"} },
})
"#;
    fs::write(root.join("zoi.lua"), lua).expect("unwrap failed");
    fs::write(root.join("input.txt"), "input-v1").expect("unwrap failed");

    let cfg = config::load().expect("unwrap failed");

    runner::run(Some("cached-task"), &[], &cfg).expect("unwrap failed");
    let count1 = fs::read_to_string(root.join("output.txt"))
        .expect("unwrap failed")
        .lines()
        .count();
    assert_eq!(count1, 1);

    runner::run(Some("cached-task"), &[], &cfg).expect("unwrap failed");
    let count2 = fs::read_to_string(root.join("output.txt"))
        .expect("unwrap failed")
        .lines()
        .count();
    assert_eq!(count2, 1, "Should have been skipped due to caching");

    fs::write(root.join("input.txt"), "input-v2").expect("unwrap failed");
    runner::run(Some("cached-task"), &[], &cfg).expect("unwrap failed");
    let count3 = fs::read_to_string(root.join("output.txt"))
        .expect("unwrap failed")
        .lines()
        .count();
    assert_eq!(count3, 2, "Should have run again after input changed");
}

#[test]
fn test_task_runner_circular_dependency_detection() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);

    let lua = r#"
project({ name = "test-circular" })
tasks({
    { cmd = "a", run = "echo a", depends_on = {"b"} },
    { cmd = "b", run = "echo b", depends_on = {"a"} },
})
"#;
    fs::write(root.join("zoi.lua"), lua).expect("unwrap failed");

    let cfg = config::load().expect("unwrap failed");
    let res = runner::run(Some("a"), &[], &cfg);

    assert!(res.is_err(), "Should detect circular dependency");
    assert!(
        res.expect_err("unwrap_err failed")
            .to_string()
            .contains("Circular dependency")
    );
}

/// Arguments to `zoi run <task> <args>` reach the command as written: each
/// is one word, and none is run as shell code.
#[test]
fn test_task_runner_passes_arguments_quoted() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);

    let print = if cfg!(windows) {
        "Write-Output"
    } else {
        r"printf '%s\\n'"
    };
    let lua = format!(
        r#"
project({{ name = "test-task-args" }})
tasks({{
    {{ cmd = "args", run = "{print} > args.txt" }},
}})
"#
    );
    fs::write(root.join("zoi.lua"), lua).expect("unwrap failed");

    let cfg = config::load().expect("unwrap failed");
    let args = vec![
        "two words".to_string(),
        "--flag".to_string(),
        "$(touch pwned)".to_string(),
        "it's; touch pwned2".to_string(),
        // PowerShell takes these for quotes too.
        "it\u{2019}s; touch pwned3; \u{2018}".to_string(),
    ];
    runner::run(Some("args"), &args, &cfg).expect("task should run");

    let written = fs::read_to_string(root.join("args.txt")).expect("output");
    assert_eq!(written.lines().collect::<Vec<_>>(), args);
    for pwned in ["pwned", "pwned2", "pwned3"] {
        assert!(!root.join(pwned).exists(), "{pwned}");
    }
}

/// How many times a task wrote to `output.txt` under `root`. The `echo` of
/// PowerShell gives an argument a line of its own.
fn run_count(root: &std::path::Path) -> usize {
    fs::read_to_string(root.join("output.txt"))
        .map_or(0, |s| s.lines().filter(|line| *line != "--release").count())
}

/// `cache_files` patterns with `**` match the files below, and the cache
/// key covers the arguments, the command and the file names, not only the
/// file contents.
#[test]
fn test_task_cache_key_covers_globs_args_command_and_names() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    fs::create_dir_all(root.join("src/deep")).expect("src");
    fs::write(root.join("src/a.txt"), "a").expect("a");
    fs::write(root.join("src/deep/b.txt"), "b").expect("b");

    let files = runner::cache_input_files(&root, &["src/**".to_string()])
        .expect("patterns should expand");
    assert_eq!(
        files,
        [
            std::path::PathBuf::from("src/a.txt"),
            std::path::PathBuf::from("src/deep/b.txt")
        ]
    );

    let manifest = |run: &str| {
        format!(
            "project({{ name = 'cache' }})\ntasks({{ {{ cmd = 'build', run = \
             \"{run} >> output.txt\", cache_files = {{ 'src/**' }} }}, {{ cmd \
             = 'none', run = 'echo none >> output.txt', cache_files = {{ \
             'nothing/*' }} }} }})\n"
        )
    };
    fs::write(root.join("zoi.lua"), manifest("echo run")).expect("zoi.lua");
    let cfg = config::load().expect("config");
    let run = |cfg: &config::ProjectConfig, task: &str, args: &[&str]| {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        runner::run(Some(task), &args, cfg).expect("task should run");
    };

    run(&cfg, "build", &[]);
    run(&cfg, "build", &[]);
    assert_eq!(run_count(&root), 1, "unchanged inputs are skipped");

    fs::write(root.join("src/deep/b.txt"), "b2").expect("b2");
    run(&cfg, "build", &[]);
    assert_eq!(run_count(&root), 2, "a changed file under ** reruns");

    run(&cfg, "build", &["--release"]);
    assert_eq!(run_count(&root), 3, "other arguments rerun");
    run(&cfg, "build", &["--release"]);
    assert_eq!(run_count(&root), 3);

    fs::rename(root.join("src/a.txt"), root.join("src/c.txt")).expect("mv");
    run(&cfg, "build", &["--release"]);
    assert_eq!(run_count(&root), 4, "a renamed file reruns");

    fs::write(root.join("zoi.lua"), manifest("echo changed")).expect("lua");
    let cfg = config::load().expect("config");
    run(&cfg, "build", &["--release"]);
    assert_eq!(run_count(&root), 5, "a changed command reruns");

    run(&cfg, "none", &[]);
    run(&cfg, "none", &[]);
    assert_eq!(run_count(&root), 7, "patterns matching nothing never skip");
}

/// A task that fails reports its exit code, which `zoi run` exits with.
#[test]
fn test_task_failure_reports_exit_code() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    fs::write(
        root.join("zoi.lua"),
        "project({ name = 'fail' })\ntasks({ { cmd = 'fail', run = 'exit 5' } \
         })\n"
    )
    .expect("zoi.lua");
    let cfg = config::load().expect("config");
    let err = runner::run(Some("fail"), &[], &cfg).expect_err("should fail");
    assert_eq!(err.to_string(), "Task 'fail' exited with code 5");
    let failed = err
        .downcast_ref::<zoi::project::executor::CommandFailed>()
        .expect("a command failure");
    assert_eq!(failed.exit_code(), 5);
}

/// Tasks find the project's packages: `.zoi/pkgs/bin` comes first on
/// `PATH`, as in `zoi dev` and the shell hook.
#[test]
fn test_task_sees_project_bin_dir() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    let bin = root.join(".zoi/pkgs/bin");
    fs::create_dir_all(&bin).expect("bin");
    let (name, script) = if cfg!(windows) {
        (
            "zoi-test-project-tool.cmd",
            "@echo from-project> output.txt\r\n"
        )
    } else {
        (
            "zoi-test-project-tool",
            "#!/bin/sh\necho from-project > output.txt\n"
        )
    };
    let tool = bin.join(name);
    fs::write(&tool, script).expect("tool");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }
    fs::write(
        root.join("zoi.lua"),
        "project({ name = 'path' })\ntasks({ { cmd = 't', run = \
         'zoi-test-project-tool' } })\n"
    )
    .expect("zoi.lua");
    let cfg = config::load().expect("config");
    runner::run(Some("t"), &[], &cfg).expect("task should find the tool");
    assert_eq!(
        fs::read_to_string(root.join("output.txt"))
            .expect("output")
            .trim_end(),
        "from-project"
    );
}

/// A cached task runs again when one of its outputs is gone.
#[test]
fn test_task_runs_again_without_its_outputs() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    fs::write(root.join("input.txt"), "input").expect("input");
    fs::create_dir(root.join("dist")).expect("dist");
    fs::write(
        root.join("zoi.lua"),
        r#"
project({ name = "outputs" })
tasks({
    {
        cmd = "build",
        run = "echo x > dist/app; echo run >> output.txt",
        cache_files = {"input.txt"},
        outputs = {"dist/**", "output.txt"},
    },
    { cmd = "useless", run = "echo run >> output.txt", outputs = {"dist"} },
})
"#
    )
    .expect("zoi.lua");
    let cfg = config::load().expect("config");
    let build = || runner::run(Some("build"), &[], &cfg).expect("build");

    build();
    build();
    assert_eq!(run_count(&root), 1, "the outputs are there");
    fs::remove_file(root.join("dist/app")).expect("remove");
    build();
    assert_eq!(run_count(&root), 2, "an output was gone");
    build();
    assert_eq!(run_count(&root), 2);

    let err = runner::run(Some("useless"), &[], &cfg)
        .expect_err("outputs need cache_files");
    assert!(err.to_string().contains("no 'cache_files'"), "{err}");
    assert_eq!(run_count(&root), 2);
}

/// Tasks without `outputs` hash as before in `zoi.lock`.
#[test]
fn test_unused_outputs_are_not_serialized() {
    let task: config::CommandSpec =
        serde_json::from_str(r#"{ "cmd": "a", "run": "b" }"#).expect("task");
    let json = serde_json::to_string(&task).expect("json");
    assert!(!json.contains("outputs"), "{json}");
}
