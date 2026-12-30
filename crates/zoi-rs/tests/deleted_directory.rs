//! What the `zoi` program does in a directory that was deleted.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::process::Output;

use common::{INSTALL, home, text, zoi};

mod common;

/// Runs `zoi` with `args` and the home `home` in a directory that is gone.
fn from_nowhere(home: &Path, args: &[&str]) -> Output {
    let gone = home.join("gone");
    fs::create_dir(&gone).expect("mkdir");
    let mut command = std::process::Command::new("sh");
    command
        .args(["-c", "cd \"$1\"; shift; rmdir \"$PWD\"; exec \"$@\"", "sh"])
        .arg(&gone);
    let zoi = zoi(home, args);
    command.arg(zoi.get_program()).args(zoi.get_args());
    for (name, value) in zoi.get_envs() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name)
        };
    }
    command.output().expect("zoi runs")
}

/// Most commands are not about the directory they are started in.
#[test]
fn what_needs_no_directory_works_without_one() {
    let home = home();
    let install = zoi(home.path(), &INSTALL).output().expect("zoi runs");
    assert!(install.status.success(), "{}", text(&install));
    let recipe = home.path().join("tool.pkg.lua");
    let recipe = recipe.to_str().expect("a path");
    for args in [
        &["list"][..],
        &["list", "--json"],
        &["why", "tool"],
        &["doctor"],
        &["history"],
        &["cache", "clear"],
        &["package", "verify"],
        &["transaction", "list"],
        &["-y", "install", recipe, "--scope", "user", "--force"],
        &["-y", "uninstall", "tool"]
    ] {
        let output = from_nowhere(home.path(), args);
        let said = text(&output);
        assert!(output.status.success(), "{args:?}: {said}");
        assert!(!said.contains("os error 2"), "{args:?}: {said}");
    }
}

/// The others say what is wrong.
#[test]
fn what_needs_a_directory_says_that_it_is_gone() {
    let home = home();
    let recipe = home.path().join("tool.pkg.lua");
    let recipe = recipe.to_str().expect("a path");
    for args in [
        &["-y", "install", "./tool.pkg.lua", "--scope", "user"][..],
        &["-y", "install", recipe, "--scope", "project"],
        &["-y", "init"],
        &["-y", "uninstall", "tool", "--scope", "project"],
        &["env"]
    ] {
        let output = from_nowhere(home.path(), args);
        let said = text(&output);
        assert!(!output.status.success(), "{args:?}: {said}");
        assert!(
            said.contains("current directory no longer exists"),
            "{args:?}: {said}"
        );
    }
}
