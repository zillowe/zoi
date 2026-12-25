//! An install that is interrupted is undone.
//!
//! The only test of this file: the request to stop is for the whole process.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use tempfile::tempdir;
use zoi::pkg::install::pipeline::request_stop;
use zoi::pkg::local::is_package_installed;

mod common;

/// Writes a recipe for `name` with `extra` at its end.
fn write_recipe(path: &Path, name: &str, extra: &str) {
    fs::create_dir_all(path.parent().expect("a directory")).expect("mkdir");
    fs::write(
        path,
        format!(
            r#"metadata({{
    name = "{name}",
    repo = "core",
    version = "1.0.0",
    description = "test fixture",
    types = {{ "source" }},
    maintainer = {{ name = "test", email = "test" }}
}})
{extra}
"#
        )
    )
    .expect("a recipe");
}

/// Interrupted while the first of two packages runs its hook, the hook
/// finishes, the second package is not installed, and the first is removed
/// again. One that was there before stays.
#[test]
fn an_interrupted_install_is_rolled_back() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    fs::write(
        root.join("zoi.lua"),
        "project({ name = \"test-project\" })\n"
    )
    .expect("zoi.lua");

    let install = |recipe: &Path| {
        zoi::install_sources(
            &[recipe.to_string_lossy().into_owned()],
            &zoi::SourceInstallOptions {
                yes: true,
                scope_override: Some(zoi::Scope::Project),
                ..Default::default()
            }
        )
    };
    let installed = |name: &str| {
        is_package_installed(name, None, None, zoi::Scope::Project)
            .expect("the store is readable")
            .is_some()
    };

    let earlier = root.join("earlier.pkg.lua");
    write_recipe(&earlier, "earlier", "");
    install(&earlier).expect("nothing interrupts this one");
    assert!(installed("earlier"));

    // The hook says that it runs, and waits for the interruption.
    let at = |name: &str| root.join(name);
    let hook = format!(
        "cat /proc/self/status > '{}'; touch '{}'; for i in $(seq 600); do [ \
         -e '{}' ] && break; sleep 0.05; done; touch '{}'",
        at("signals").display(),
        at("running").display(),
        at("interrupted").display(),
        at("finished").display()
    );
    write_recipe(
        &root.join("base/base.pkg.lua"),
        "base",
        &format!("hooks({{ post_install = {{ [[{hook}]] }} }})")
    );
    let app = root.join("app.pkg.lua");
    write_recipe(
        &app,
        "app",
        &format!(
            "dependencies({{ runtime = {{ \"zoi:./base\" }} }})\nhooks({{ \
             pre_install = {{ [[touch '{}']] }} }})",
            at("app-started").display()
        )
    );

    let (running, interrupted) = (at("running"), at("interrupted"));
    let user = std::thread::spawn(move || {
        let start = Instant::now();
        while !running.exists() {
            if start.elapsed() > Duration::from_secs(60) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // What the first Ctrl+C does.
        let before = request_stop();
        fs::write(interrupted, "").expect("the hook goes on");
        !before
    });
    let error = install(&app).expect_err("it was interrupted");
    assert!(
        user.join().expect("no panic"),
        "the hook never ran: {error:#}"
    );

    assert!(format!("{error:#}").contains("interrupted"), "{error:#}");
    assert!(at("finished").exists(), "the hook was cut off");
    assert!(!at("app-started").exists(), "another package was started");
    assert!(!installed("base"), "what was installed is removed again");
    assert!(!installed("app"));
    assert!(installed("earlier"), "what was there before stays");

    let signals = fs::read_to_string(at("signals")).expect("a status");
    let ignored = signals
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .expect("the ignored signals");
    // SIGHUP and SIGINT.
    assert_eq!(ignored & 0b11, 0b11, "a closed terminal ends the hook");

    // The request is forgotten: the next install works.
    install(&app).expect("it is not interrupted again");
    assert!(installed("base") && installed("app"));
}
