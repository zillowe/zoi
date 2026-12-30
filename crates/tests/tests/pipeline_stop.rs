//! Stopping a running install.
//!
//! The only test of this file: the request to stop is for the whole process.

use std::sync::Mutex;

use zoi::pkg::install::pipeline::{
    self, Gate, Lane, Task, Workers, install_started, request_stop, reset_stop
};

/// Asked to stop, the pipeline finishes the running install, starts no other
/// and reports a failure, so that the caller undoes what was installed.
#[test]
fn a_stop_lets_the_running_install_finish() {
    let task = |id: &str, deps: &[&str]| Task {
        id: id.to_string(),
        deps: deps.iter().map(ToString::to_string).collect(),
        lane: Lane::Download,
        size: 0
    };
    let tasks = [task("a", &[]), task("b", &["a"])];
    let workers = || Workers {
        downloads: 2,
        jobs: 2,
        installs: 2
    };
    let installed = Mutex::new(Vec::new());
    let run = |stop: bool| {
        pipeline::run(
            &tasks,
            Gate::Overlap,
            workers(),
            |id| Ok(id.to_string()),
            |_| Ok(pipeline::Order::new()),
            |id, _| {
                if stop {
                    assert!(install_started());
                    assert!(!request_stop(), "the first request");
                }
                installed.lock().expect("lock").push(id.to_string());
                Ok(())
            }
        )
    };

    reset_stop();
    assert!(!install_started());
    let failures = run(true).expect_err("stopped");
    assert_eq!(*installed.lock().expect("lock"), ["a"]);
    assert_eq!(failures.len(), 1);
    assert!(failures.iter().all(|failure| failure.id.is_none()));

    reset_stop();
    assert_eq!(run(false).expect("runs again"), 2);
}
