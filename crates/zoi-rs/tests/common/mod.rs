//! The `zoi` program, with a home of its own, for tests that run it.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use tempfile::{TempDir, tempdir};

/// `zoi` with `args` and a home of its own in `home`.
pub(crate) fn zoi(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zoi"));
    command
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("ZOI_TEST", "1")
        .stdin(Stdio::null());
    for name in [
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "ZOI_DB_DIR"
    ] {
        command.env_remove(name);
    }
    command
}

/// What `output` says.
pub(crate) fn text(output: &Output) -> String {
    format!(
        "{}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A home with the recipe `tool.pkg.lua`, whose hook leaves the file `ran`
/// after it is installed.
pub(crate) fn home() -> TempDir {
    let home = tempdir().expect("tempdir");
    fs::write(
        home.path().join("tool.pkg.lua"),
        format!(
            r#"metadata({{ name = "tool", repo = "core", version = "1.0.0", description = "test", types = {{ "source" }}, maintainer = {{ name = "t", email = "t@example.com" }} }})
hooks({{ post_install = {{ "echo from the hook; touch '{}'" }} }})"#,
            home.path().join("ran").display()
        )
    )
    .expect("recipe");
    home
}

/// Installs the tool of [`home`].
pub(crate) const INSTALL: [&str; 5] =
    ["-y", "install", "./tool.pkg.lua", "--scope", "user"];
