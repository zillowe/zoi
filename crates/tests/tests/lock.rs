//! Integration tests for Zoi process-wide recursive locking.

use tempfile::tempdir;
use zoi::pkg::lock;

mod common;

#[test]
fn test_recursive_locking_in_same_thread() {
    let mut ctx = common::TestContextGuard::acquire();
    let home = tempdir().expect("temporary home should be created");
    ctx.set_env_var("HOME", home.path());

    // First acquisition
    let guard1 =
        lock::acquire_lock().expect("First acquisition should succeed");

    // Second acquisition (recursive)
    let guard2 = lock::acquire_lock()
        .expect("Second acquisition should succeed (recursive)");

    // Third acquisition (recursive)
    let guard3 =
        lock::acquire_lock().expect("Third acquisition should succeed");

    // Dropping guards should not release the file lock until the last one is
    // dropped
    drop(guard3);
    drop(guard2);

    // We should still be able to perform operations that require the lock
    // (In this test we just verify we can still hold guard1)

    drop(guard1);

    // Now the lock should be fully released. We should be able to acquire it
    // again.
    let _guard4 = lock::acquire_lock()
        .expect("Acquisition after full release should succeed");
}

#[test]
fn test_lock_skipping_via_env() {
    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("ZOI_SKIP_LOCK", "1");

    let guard = lock::acquire_lock().expect("Should succeed with skip enabled");
    // This should return a no-op guard that doesn't actually create a file or
    // block

    let guard2 = lock::acquire_lock()
        .expect("Should succeed recursively even with skip");
    drop(guard2);
    drop(guard);
}

/// Set for a copy of this program that holds the lock as a helper does.
#[cfg(unix)]
const HOLDS: &str = "ZOI_TEST_HOLDS_THE_LOCK";

/// The helper that holds the system's lock, in a process of its own.
#[cfg(unix)]
struct Helper {
    process: std::process::Child,
    input: Option<std::process::ChildStdin>,
    /// What the others join its lock with.
    id: String
}

#[cfg(unix)]
impl Helper {
    /// Starts one for this process, as if it ran `command`.
    fn start(command: &str) -> Self {
        use std::io::{BufRead as _, Write as _};
        use std::process::{Command, Stdio};

        let mut process =
            Command::new(std::env::current_exe().expect("this program"))
                .args(["--exact", "a_helper_that_holds_the_lock"])
                .arg("--nocapture")
                .env(HOLDS, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("the helper starts");
        let mut input = process.stdin.take().expect("its input");
        let request = serde_json::json!({
            "pid": std::process::id(),
            "command": command,
            "timeout": 0
        });
        writeln!(input, "{request}").expect("it reads");
        let output = process.stdout.take().expect("its output");
        let answer: serde_json::Value = std::io::BufReader::new(output)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| serde_json::from_str(&line).ok())
            .expect("an answer");
        let id = answer
            .pointer("/holds/id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| panic!("it holds the lock: {answer}"))
            .to_string();
        Self {
            process,
            input: Some(input),
            id
        }
    }
}

/// Not a test of its own: the program that [`Helper`] starts.
#[cfg(unix)]
#[test]
fn a_helper_that_holds_the_lock() {
    if std::env::var_os(HOLDS).is_some() {
        lock::hold_for_caller().expect("the helper");
    }
}

/// A helper holds the lock from its start until the Zoi that started it is
/// gone; until then nobody else gets it but the other helpers of that Zoi.
#[cfg(unix)]
#[test]
fn a_helper_holds_the_lock_for_the_whole_command() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("ZOI_LOCK_TIMEOUT", "0");
    let mut helper = Helper::start("zoi install https://me:pw@x.org/a.zpa");

    let refused = lock::acquire_lock().err().expect("taken").to_string();
    assert!(refused.contains("`zoi install "), "{refused}");
    assert!(refused.contains("started by "), "{refused}");
    assert!(lock::is_held());

    let joined = lock::join(Some(&helper.id)).expect("a helper joins it");
    assert!(lock::join(Some("another")).is_err());

    // The Zoi that started both ends, and one helper is still at work.
    helper.input.take();
    assert!(helper.process.wait().expect("it ends").success());
    std::thread::scope(|threads| {
        let other = threads.spawn(|| lock::acquire_lock().is_err());
        assert!(
            other.join().expect("no panic"),
            "it still changes something"
        );
    });
    assert!(lock::join(Some(&helper.id)).is_err(), "nobody holds it now");
    drop(joined);
    let guard = lock::acquire_lock().expect("it is free");

    // Whoever can open the lock can take it: only its owner can.
    let dir = zoi_core::utils::get_user_state_dir()
        .expect("the state directory")
        .join("pkgs");
    let mode = |file: &str| {
        let path = dir.join(file);
        let metadata = std::fs::metadata(&path).expect("it is there");
        metadata.permissions().mode() & 0o777
    };
    assert_eq!(mode("changes.lock"), 0o600);
    assert_eq!(mode("helpers.lock"), 0o600);
    assert_eq!(mode("changes.json"), 0o644);
    drop(guard);
}

/// The kernel releases the lock of a helper that is killed.
#[cfg(unix)]
#[test]
fn a_killed_helper_leaves_no_lock() {
    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("ZOI_LOCK_TIMEOUT", "0");
    let mut helper = Helper::start("zoi update");
    assert!(lock::acquire_lock().is_err());
    helper.process.kill().expect("it runs");
    helper.process.wait().expect("it ends");
    drop(lock::acquire_lock().expect("it is free"));
}

/// A hook that starts Zoi would wait for the Zoi that waits for the hook.
#[cfg(target_os = "linux")]
#[test]
fn a_zoi_started_by_the_one_with_the_lock_does_not_wait() {
    let _ctx = common::TestContextGuard::acquire();
    let _guard = lock::acquire_lock().expect("the lock");
    let output =
        std::process::Command::new(std::env::current_exe().expect("this"))
            .args(["--exact", "a_zoi_in_a_hook", "--nocapture"])
            .env(HOLDS, "1")
            .output()
            .expect("it runs");
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said}");
}

/// Not a test of its own: the Zoi in the hook.
#[cfg(target_os = "linux")]
#[test]
fn a_zoi_in_a_hook() {
    if std::env::var_os(HOLDS).is_some() {
        let start = std::time::Instant::now();
        let refused = lock::acquire_lock().err().expect("it is taken");
        assert!(refused.to_string().contains("waits for this"), "{refused}");
        assert!(start.elapsed() < std::time::Duration::from_secs(30));
    }
}
