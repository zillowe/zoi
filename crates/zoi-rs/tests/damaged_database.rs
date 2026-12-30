//! What the `zoi` program does with a damaged database.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};

use common::{INSTALL, home, text, zoi};

mod common;

/// The database of installed packages of the home `home`.
fn database(home: &Path) -> PathBuf {
    home.join(".local/share/zoi/pkgs/db/local.db")
}

/// What `zoi` says to `args`, which must work.
fn run(home: &Path, args: &[&str]) -> String {
    let output = zoi(home, args).output().expect("zoi runs");
    let said = text(&output);
    assert!(output.status.success(), "{args:?}: {said}");
    said
}

#[test]
fn a_damaged_database_is_made_again() {
    let home = home();
    let home = home.path();
    run(home, &INSTALL);
    let path = database(home);
    let whole = fs::read(&path).expect("database");
    let half = whole.get(..whole.len() / 2).expect("half").to_vec();
    let noise = b"no database at all. ".repeat(500);
    for (what, content) in [("cut", half), ("noise", noise)] {
        for side in ["local.db-wal", "local.db-shm"] {
            let _ = fs::remove_file(path.with_file_name(side));
        }
        fs::write(&path, &content).expect("write");

        // What only reads says so and leaves it.
        for args in [&["list"][..], &["doctor"]] {
            let said = run(home, args);
            assert!(said.contains("is damaged"), "{what}: {said}");
            assert!(said.contains("doctor --rebuild-db"), "{what}: {said}");
        }
        assert_eq!(fs::read(&path).expect("read"), content, "{what}");
        run(home, &["mark", "--as-explicit", "tool"]);
        assert_ne!(fs::read(&path).expect("read"), content, "{what}");
        let said = run(home, &["list"]);
        assert!(!said.contains("damaged"), "{what}: {said}");
    }
    let kept = path.with_file_name("local.db.old");
    assert!(kept.is_file(), "the damaged one is kept");
}

/// An empty one, or none, is filled again too, and nobody needs to know.
#[test]
fn an_emptied_database_is_filled_again() {
    let home = home();
    let home = home.path();
    run(home, &INSTALL);
    let path = database(home);
    let packages = || {
        rusqlite::Connection::open(&path)
            .and_then(|conn| {
                conn.query_row("SELECT count(*) FROM packages", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .expect("packages")
    };
    assert_eq!(packages(), 1);
    for remove in [false, true] {
        for side in ["local.db-wal", "local.db-shm"] {
            let _ = fs::remove_file(path.with_file_name(side));
        }
        if remove {
            fs::remove_file(&path).expect("remove");
        } else {
            fs::write(&path, "").expect("empty");
        }
        run(home, &["mark", "--as-explicit", "tool"]);
        assert_eq!(packages(), 1, "removed: {remove}");
    }
}
