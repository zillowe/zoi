//! What the `zoi` program does when its output cannot be written.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use tempfile::{TempDir, tempdir};

/// An output that takes nothing.
#[derive(Debug, Clone, Copy)]
enum Broken {
    /// A file on a full disk.
    Full,
    /// A pipe whose reader left.
    Closed
}

impl Broken {
    /// It, for a program.
    fn stdio(self) -> Stdio {
        match self {
            Self::Full => fs::File::options()
                .write(true)
                .open("/dev/full")
                .expect("/dev/full")
                .into(),
            Self::Closed => std::io::pipe().expect("a pipe").1.into()
        }
    }
}

/// `zoi` with `args` and a home of its own in `home`.
fn zoi(home: &Path, args: &[&str]) -> Command {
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
fn text(output: &Output) -> String {
    format!(
        "{}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The transaction logs below `dir`: those that are not finished, and those
/// that are.
fn logs(dir: &Path) -> (usize, usize) {
    let (mut open, mut finished) = (0, 0);
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("a directory").flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                if dir.ends_with("transactions/history") {
                    finished += 1;
                } else if dir.ends_with("transactions") {
                    open += 1;
                }
            }
        }
    }
    (open, finished)
}

/// A home with the recipe `tool.pkg.lua`, whose hook leaves the file `ran`
/// after it is installed.
fn home() -> TempDir {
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
const INSTALL: [&str; 5] =
    ["-y", "install", "./tool.pkg.lua", "--scope", "user"];

#[test]
fn an_install_goes_on_when_nothing_can_be_printed() {
    for broken in [Broken::Full, Broken::Closed] {
        let home = home();
        let status = zoi(home.path(), &INSTALL)
            .stdout(broken.stdio())
            .stderr(broken.stdio())
            .status()
            .expect("zoi runs");
        assert!(status.success(), "{broken:?}: {status}");
        assert!(home.path().join("ran").exists(), "{broken:?}: the hook ran");
        assert_eq!(logs(home.path()), (0, 1), "{broken:?}");
        let list = zoi(home.path(), &["list"]).output().expect("zoi runs");
        assert!(text(&list).contains("tool"), "{}", text(&list));
    }
}

#[test]
fn a_list_ends_without_a_panic_when_it_cannot_be_printed() {
    let home = home();
    let install = zoi(home.path(), &INSTALL).output().expect("zoi runs");
    assert!(install.status.success(), "{}", text(&install));
    for args in [&["list"][..], &["list", "--json"], &["history"]] {
        // Quietly, as other programs do.
        let output = zoi(home.path(), args)
            .stdout(Broken::Closed.stdio())
            .output()
            .expect("zoi runs");
        assert_eq!(output.status.code(), Some(141), "{}", text(&output));
        assert_eq!(output.stderr, b"", "{}", text(&output));

        // Whoever wrote it to a file has to know that it is not all there.
        let output = zoi(home.path(), args)
            .stdout(Broken::Full.stdio())
            .output()
            .expect("zoi runs");
        let said = text(&output);
        assert_eq!(output.status.code(), Some(1), "{said}");
        assert!(said.contains("No space left on device"), "{said}");
        assert!(!said.contains("panicked"), "{said}");

        let status = zoi(home.path(), args)
            .stdout(Broken::Full.stdio())
            .stderr(Broken::Full.stdio())
            .status()
            .expect("zoi runs");
        assert_eq!(status.code(), Some(1), "{args:?}");
    }
}
