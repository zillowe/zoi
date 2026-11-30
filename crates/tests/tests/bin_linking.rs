//! Linking a package's `bins`: only programs count, and a program a package
//! installed itself is never replaced by a shim.
//!
//! System packages install their programs straight into `/usr/bin`, and also
//! ship files named after them that are not programs (the bash completion
//! `share/bash-completion/completions/starship`). Linking used to take that
//! completion for the binary and put a shim at `/usr/bin/starship`, replacing
//! the program.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

use tempfile::tempdir;
use zoi_core::utils::{
    is_executable_file, is_zoi_shim, shim_would_replace_a_file
};

#[test]
fn only_files_with_an_execute_bit_are_programs() {
    let tmp = tempdir().expect("tempdir");
    let program = tmp.path().join("starship");
    let completion = tmp.path().join("completion");
    fs::write(&program, "").expect("write");
    fs::write(&completion, "").expect("write");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
        .expect("chmod");
    fs::set_permissions(&completion, fs::Permissions::from_mode(0o644))
        .expect("chmod");

    assert!(is_executable_file(&program));
    assert!(
        !is_executable_file(&completion),
        "a completion is not a program"
    );
    assert!(
        !is_executable_file(tmp.path()),
        "a directory is not a program"
    );
    assert!(!is_executable_file(&tmp.path().join("missing")));
}

#[test]
fn shims_are_links_to_zoi_and_programs_are_not() {
    let tmp = tempdir().expect("tempdir");
    let zoi = tmp.path().join("zoi");
    fs::write(&zoi, "").expect("write");
    let shim = tmp.path().join("starship-shim");
    symlink(&zoi, &shim).expect("symlink");
    let program = tmp.path().join("starship");
    fs::write(&program, "").expect("write");
    let other_link = tmp.path().join("vi");
    symlink(&program, &other_link).expect("symlink");

    assert!(is_zoi_shim(&shim));
    assert!(!is_zoi_shim(&program), "a real program is never replaced");
    assert!(!is_zoi_shim(&other_link), "a package's own link is kept");
}

#[test]
fn a_shim_never_replaces_a_file_but_may_replace_a_shim() {
    let tmp = tempdir().expect("tempdir");
    let zoi = tmp.path().join("zoi");
    fs::write(&zoi, "").expect("write");

    let program = tmp.path().join("starship");
    fs::write(&program, "").expect("write");
    assert!(shim_would_replace_a_file(&program), "the program stays");

    let old_shim = tmp.path().join("eza");
    symlink(&zoi, &old_shim).expect("symlink");
    assert!(!shim_would_replace_a_file(&old_shim), "a shim is refreshed");

    let missing = tmp.path().join("bat");
    assert!(
        !shim_would_replace_a_file(&missing),
        "a missing file is linked"
    );

    let dir = tmp.path().join("dir");
    fs::create_dir(&dir).expect("mkdir");
    assert!(
        !shim_would_replace_a_file(&dir),
        "a directory is not skipped: replacing it fails as before"
    );
}
