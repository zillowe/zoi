//! Finding a program inside a target root before running it there.
#![cfg(unix)]

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi_system::kernel::program_in_root;

#[test]
fn a_bare_name_is_found_in_the_targets_standard_directories() {
    let root = tempdir().expect("tempdir");
    fs::create_dir_all(root.path().join("usr/bin")).expect("dirs");
    let depmod = root.path().join("usr/bin/depmod");
    fs::write(&depmod, "").expect("file");
    assert_eq!(
        program_in_root(root.path(), "depmod"),
        Path::new("depmod"),
        "a file that is not a program"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&depmod, fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }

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
