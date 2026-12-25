//! The launcher that starts the installer as root, with programs standing in
//! for `sudo`, `pkexec` and `id`.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

/// Writes the program `name` with the shell script `body` into `dir`.
fn program(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("written");
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&path, mode).expect("executable");
}

/// `pkexec` is asked to stay in the folder, where files named in the
/// arguments are, and to pass on which zoi to run, but not a password.
#[test]
fn pkexec_keeps_the_folder_and_zoi() {
    // The launcher is a bash script, as on every live system.
    if !Path::new("/bin/bash").exists() {
        return;
    }
    let dir = tempfile::tempdir().expect("a directory");
    program(dir.path(), "id", "echo 1000");
    program(dir.path(), "sudo", "exit 1");
    program(
        dir.path(),
        "pkexec",
        "for a in \"$@\"; do echo \"$a\"; done"
    );
    let launcher = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("data/zoios-installer-gui-launch");
    let output = Command::new("/bin/bash")
        .arg(launcher)
        .args(["--config", "answers.json"])
        .env_clear()
        .env("PATH", dir.path())
        .env("HOME", dir.path())
        .env("ZOI", "/opt/zoi")
        .env("ZOIOS_CREDS_DECRYPTION_KEY", "a secret")
        .env("ZOIOS_INSTALLER_GUI", "/opt/gui")
        .output()
        .expect("the launcher runs");
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let words: Vec<&str> = printed.lines().collect();
    assert_eq!(
        words,
        [
            "--keep-cwd",
            "env",
            "ZOI=/opt/zoi",
            "/opt/gui",
            "--config",
            "answers.json"
        ],
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
