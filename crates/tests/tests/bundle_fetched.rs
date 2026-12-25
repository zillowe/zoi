//! Files that `prepare()` fetches are bundled into the `.zsa` in full.
//!
//! The bundler counts fetched files instead of printing one line per file
//! (vendored cargo homes and Go modules run to tens of thousands of files and
//! overflowed CI job logs). Every fetched file, nested or a symlink, must
//! still end up in the archive.
//!
//! The recipe is written for `bash` and makes a symlink.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;

use tempfile::tempdir;

mod common;

#[test]
fn every_fetched_file_is_bundled() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_dir = root.join("vendored");
    fs::create_dir_all(&pkg_dir).expect("create package dir");
    let pkg_lua = pkg_dir.join("vendored.pkg.lua");

    // A small stand-in for a vendored dependency tree: 200 nested files and
    // a symlink.
    let lua_code = r#"
metadata({
    name = "vendored",
    repo = "test",
    version = "1.0.0",
    description = "Test package",
    maintainer = { name = "test", email = "test@example.com" },
    types = { "source" }
})

function prepare()
    cmd([[
        for d in 1 2 3 4; do
            mkdir -p "cargo-home/registry/crate-$d/src"
            for f in $(seq 1 50); do
                echo "$d-$f" > "cargo-home/registry/crate-$d/src/f$f.rs"
            done
        done
        ln -s registry/crate-1/src/f1.rs cargo-home/first.rs
        mkdir -p empty/inner
    ]], { check = true })
end

function package()
end
"#;
    fs::write(&pkg_lua, lua_code).expect("write pkg.lua");

    zoi::bundle_package(&pkg_lua, Some(&root), None, None, None)
        .expect("bundling failed");
    let zsa_path = root.join("vendored-1.0.0-1.zsa");
    assert!(zsa_path.exists(), ".zsa bundle should exist");

    let file = fs::File::open(&zsa_path).expect("open bundle");
    let decoder = zstd::stream::read::Decoder::new(file).expect("decoder");
    let mut archive = tar::Archive::new(decoder);

    let mut fetched = BTreeSet::new();
    let mut link_target = None;
    let mut directories = Vec::new();
    for entry in archive.entries().expect("entries") {
        let entry = entry.expect("entry");
        let path = entry.path().expect("path").to_string_lossy().into_owned();
        if entry.header().entry_type().is_dir() {
            directories.push(path.trim_end_matches('/').to_string());
            continue;
        }
        if path == "cargo-home/first.rs" {
            link_target = entry
                .link_name()
                .expect("link name")
                .map(|t| t.to_string_lossy().into_owned());
        }
        if path.starts_with("cargo-home/") {
            fetched.insert(path);
        }
    }

    // 4 crates x 50 files, plus the symlink.
    assert_eq!(fetched.len(), 201, "every fetched file should be bundled");
    assert!(fetched.contains("cargo-home/registry/crate-4/src/f50.rs"));
    assert_eq!(
        link_target.as_deref(),
        Some("registry/crate-1/src/f1.rs"),
        "the symlink should be bundled as a link"
    );
    // Only the empty directory needs an entry of its own.
    assert_eq!(directories, ["empty/inner"]);
}
