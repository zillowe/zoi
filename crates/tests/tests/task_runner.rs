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

    let lua = r#"
project({ name = "test-task-args" })
tasks({
    { cmd = "args", run = "printf '%s\\n' > args.txt" },
})
"#;
    fs::write(root.join("zoi.lua"), lua).expect("unwrap failed");

    let cfg = config::load().expect("unwrap failed");
    let args = vec![
        "two words".to_string(),
        "--flag".to_string(),
        "$(touch pwned)".to_string(),
        "it's; touch pwned2".to_string(),
    ];
    runner::run(Some("args"), &args, &cfg).expect("task should run");

    let written = fs::read_to_string(root.join("args.txt")).expect("output");
    assert_eq!(
        written,
        "two words\n--flag\n$(touch pwned)\nit's; touch pwned2\n"
    );
    assert!(!root.join("pwned").exists());
    assert!(!root.join("pwned2").exists());
}
