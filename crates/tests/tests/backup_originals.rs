//! Pristine copies of `backup` files are kept in the package's version
//! directory, not next to the files (which filled `/etc` with `.zoiorig`).

use std::path::Path;

use zoi_core::utils::{
    BACKUP_ORIGINALS_DIR, backup_original_path, legacy_backup_original_path
};

mod common;

#[test]
fn system_files_are_mirrored_under_the_version_directory() {
    let _ctx = common::TestContextGuard::acquire();
    let version_dir = Path::new("/var/lib/zoi/pkgs/store/abc-glibc/2.44");

    assert_eq!(
        backup_original_path(version_dir, Path::new("/etc/gai.conf")),
        version_dir
            .join(BACKUP_ORIGINALS_DIR)
            .join("root/etc/gai.conf")
    );
    assert_eq!(
        backup_original_path(version_dir, &version_dir.join("conf/app.toml")),
        version_dir
            .join(BACKUP_ORIGINALS_DIR)
            .join("store/conf/app.toml"),
        "files inside the version directory keep their store path"
    );
}

#[test]
fn the_old_location_was_next_to_the_file() {
    assert_eq!(
        legacy_backup_original_path(Path::new("/etc/gai.conf")),
        Path::new("/etc/gai.conf.zoiorig")
    );
    assert_eq!(
        legacy_backup_original_path(Path::new("/etc/hostname")),
        Path::new("/etc/hostname.zoiorig")
    );
}

#[test]
fn a_kept_config_file_gets_its_new_version_next_to_it() {
    assert_eq!(
        zoi_core::utils::zoinew_path(Path::new("/etc/passwd")),
        Path::new("/etc/passwd.zoinew"),
        "a file without an extension gets one dot"
    );
    assert_eq!(
        zoi_core::utils::zoinew_path(Path::new("/etc/resolv.conf")),
        Path::new("/etc/resolv.conf.zoinew")
    );
}
