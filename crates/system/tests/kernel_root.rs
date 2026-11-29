//! Finding a program inside a target root before running it there.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi_system::kernel::program_in_root;

#[test]
fn a_bare_name_is_found_in_the_targets_standard_directories() {
    let root = tempdir().expect("tempdir");
    fs::create_dir_all(root.path().join("usr/bin")).expect("dirs");
    fs::write(root.path().join("usr/bin/depmod"), "").expect("file");

    assert_eq!(
        program_in_root(root.path(), "depmod"),
        Path::new("/usr/bin/depmod"),
        "the path inside the target, not on the host"
    );
}

#[test]
fn paths_and_unknown_programs_are_left_as_given() {
    let root = tempdir().expect("tempdir");
    assert_eq!(
        program_in_root(root.path(), "/usr/bin/locale-gen"),
        Path::new("/usr/bin/locale-gen")
    );
    assert_eq!(program_in_root(root.path(), "dracut"), Path::new("dracut"));
}
