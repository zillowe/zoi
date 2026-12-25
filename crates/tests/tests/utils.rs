//! Tests for general Zoi utility functions.

use zoi::pkg::utils;

mod common;

#[test]
fn user_paths_should_prefer_xdg_directories() {
    let mut ctx = common::TestContextGuard::acquire();
    let root = tempfile::tempdir().expect("temporary root should exist");
    let config = root.path().join("config");
    let data = root.path().join("data");
    let cache = root.path().join("cache");
    let state = root.path().join("state");
    ctx.set_env_var("XDG_CONFIG_HOME", &config);
    ctx.set_env_var("XDG_DATA_HOME", &data);
    ctx.set_env_var("XDG_CACHE_HOME", &cache);
    ctx.set_env_var("XDG_STATE_HOME", &state);

    assert_eq!(
        utils::get_user_config_dir().expect("config directory should resolve"),
        config.join("zoi")
    );
    assert_eq!(
        utils::get_user_data_dir().expect("data directory should resolve"),
        data.join("zoi")
    );
    assert_eq!(
        utils::get_user_cache_dir().expect("cache directory should resolve"),
        cache.join("zoi")
    );
    assert_eq!(
        utils::get_user_state_dir().expect("state directory should resolve"),
        state.join("zoi")
    );
    assert_eq!(
        utils::get_store_base_dir(zoi::pkg::types::Scope::User)
            .expect("user store should resolve"),
        data.join("zoi/pkgs/store")
    );
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
#[test]
fn relative_xdg_paths_should_fall_back_to_the_standard_unix_locations() {
    let mut ctx = common::TestContextGuard::acquire();
    let home = tempfile::tempdir().expect("temporary home should exist");
    ctx.set_env_var("HOME", home.path());
    ctx.set_env_var("XDG_DATA_HOME", "relative-data");

    assert_eq!(
        utils::get_user_data_dir().expect("data directory should resolve"),
        home.path().join(".local/share/zoi")
    );
}

#[test]
fn project_paths_should_remain_in_the_project_zoi_directory() {
    let mut ctx = common::TestContextGuard::acquire();
    let project = tempfile::tempdir().expect("temporary project should exist");
    ctx.set_current_dir(project.path());

    assert_eq!(
        utils::get_store_base_dir(zoi::pkg::types::Scope::Project)
            .expect("project store should resolve"),
        project.path().join(".zoi/pkgs/store")
    );
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
#[test]
fn system_paths_should_follow_fhs_on_unix() {
    assert_eq!(
        utils::get_system_config_dir(),
        std::path::PathBuf::from("/etc/zoi")
    );
    assert_eq!(
        utils::get_system_data_dir(),
        std::path::PathBuf::from("/var/lib/zoi")
    );
    assert_eq!(
        utils::get_system_cache_dir(),
        std::path::PathBuf::from("/var/cache/zoi")
    );
}

/// CI runs the tests as root, whose archive cache is the system's
/// (`/var/cache/zoi/archives`): no test may see or change it.
#[test]
fn the_archive_cache_of_a_test_is_its_own() {
    let mut ctx = common::TestContextGuard::acquire();
    let home = tempfile::tempdir().expect("home");
    let target = tempfile::tempdir().expect("target root");
    ctx.set_env_var("HOME", home.path());
    let is_own = || {
        for dir in zoi_core::cache::archive_cache_dirs().expect("caches") {
            let own =
                dir.starts_with(home.path()) || dir.starts_with(target.path());
            assert!(own, "{}", dir.display());
        }
    };

    is_own();
    common::TestContextGuard::set_sysroot(target.path().to_path_buf());
    is_own();
}

#[test]
fn test_generate_package_id() {
    let id1 = utils::generate_package_id("zoidberg", "core", "hello");
    let id2 = utils::generate_package_id("zoidberg", "core", "hello");
    let id3 = utils::generate_package_id("zoidberg", "community", "hello");

    assert_eq!(id1, id2);
    assert_ne!(id1, id3);
    assert_eq!(id1.len(), 32);
}

#[test]
fn test_get_package_dir_name() {
    let id = "abc123def4567890abc123def4567890";
    let dir_name = utils::get_package_dir_name(id, "hello");
    assert_eq!(dir_name, "abc123def4567890abc123def4567890-hello");
}

#[test]
fn get_filename_from_url_should_exclude_query_and_fragment() {
    assert_eq!(
        zoi::pkg::install::util::get_filename_from_url(
            "https://example.test/releases/zoi-1.0.zpa?token=value#ignored"
        ),
        Some("zoi-1.0.zpa")
    );
}

/// A registry-supplied `final_url` is untrusted input that becomes a cache
/// path component. Anything that is not a single inert file name must be
/// rejected so the download cannot be redirected outside the cache root.
#[test]
fn get_filename_from_url_rejects_traversal_and_non_components() {
    for hostile in [
        // Encoded separators that survive naive `rsplit('/')`.
        "https://example.test/..%2F..%2Fetc%2Fpasswd",
        "https://example.test/a%2F..%2F..%2Fevil.zpa",
        // Dot segments.
        "https://example.test/..",
        "https://example.test/.",
        // Empty and missing names.
        "https://example.test/",
        "",
        // A backslash is a separator on Windows.
        "https://example.test/..\\..\\evil.zpa",
        // Windows reserved device names.
        "https://example.test/CON",
        "https://example.test/nul.zpa",
        // A NUL byte truncates the name at the syscall boundary.
        "https://example.test/evil%00.zpa"
    ] {
        assert_eq!(
            zoi::pkg::install::util::get_filename_from_url(hostile),
            None,
            "URL '{hostile}' must not yield a usable path component"
        );
    }
}

/// The accepted cases still work, so hardening did not break normal downloads.
#[test]
fn get_filename_from_url_accepts_ordinary_names() {
    for (url, expected) in [
        ("https://example.test/releases/zoi-1.0.zpa", "zoi-1.0.zpa"),
        ("https://example.test/zoi-2.0.zpa?token=x", "zoi-2.0.zpa"),
        ("https://example.test/zoi-3.0.zpa#frag", "zoi-3.0.zpa"),
        // Dots inside a name are fine; only a whole `.`/`..` is not.
        ("https://example.test/zoi..1.0.zpa", "zoi..1.0.zpa"),
        ("https://example.test/a.b.c", "a.b.c"),
        // A Windows reserved stem is only rejected as the whole stem.
        ("https://example.test/CONSOLE.zpa", "CONSOLE.zpa"),
        ("https://example.test/NULLFILE.zpa", "NULLFILE.zpa"),
        // Snapshot versions; these used to fall back to one shared name.
        (
            "https://example.test/glibc-2.44+r50+g1848099f063e-linux-amd64.\
             main.zpa",
            "glibc-2.44+r50+g1848099f063e-linux-amd64.main.zpa"
        )
    ] {
        assert_eq!(
            zoi::pkg::install::util::get_filename_from_url(url),
            Some(expected),
            "URL '{url}' should yield '{expected}'"
        );
    }
}

#[test]
fn test_is_safe_path() {
    use std::path::Path;
    let base = Path::new("/tmp/zoi-staging");

    // Safe paths
    assert!(zoi::utils::is_safe_path(base, Path::new("bin/hello")));
    assert!(zoi::utils::is_safe_path(base, Path::new("./bin/hello")));
    assert!(zoi::utils::is_safe_path(
        base,
        Path::new("usr/lib/libtest.so")
    ));

    // Dangerous paths (traversal)
    assert!(!zoi::utils::is_safe_path(base, Path::new("../etc/shadow")));
    assert!(!zoi::utils::is_safe_path(
        base,
        Path::new("bin/../../etc/shadow")
    ));
    assert!(!zoi::utils::is_safe_path(base, Path::new("/etc/shadow")));
}

#[test]
fn safe_join_should_reject_traversal_and_absolute_paths() {
    let base = tempfile::tempdir().expect("temporary base should exist");

    assert!(
        zoi::utils::safe_join(base.path(), std::path::Path::new("../outside"))
            .is_err()
    );
    assert!(
        zoi::utils::safe_join(base.path(), std::path::Path::new("/outside"))
            .is_err()
    );
    assert!(
        zoi::utils::safe_join(base.path(), std::path::Path::new("nested/file"))
            .is_ok()
    );
}

#[test]
fn path_components_should_reject_separators_and_parent_components() {
    assert!(zoi::utils::validate_path_component("binary").is_ok());
    assert!(zoi::utils::validate_path_component("../binary").is_err());
    assert!(zoi::utils::validate_path_component("bin/child").is_err());
    assert!(zoi::utils::validate_path_component("bin\\child").is_err());
}

#[cfg(unix)]
#[test]
fn read_file_within_should_reject_symlinked_targets() {
    let base = tempfile::tempdir().expect("temporary base should exist");
    let outside = tempfile::tempdir().expect("temporary outside should exist");
    let outside_file = outside.path().join("secret");
    std::fs::write(&outside_file, "secret")
        .expect("outside file should be written");
    std::os::unix::fs::symlink(&outside_file, base.path().join("link"))
        .expect("link should be created");

    assert!(
        zoi::utils::read_file_within(base.path(), &base.path().join("link"))
            .is_err()
    );
}

#[test]
fn placeholder_paths_should_reject_parent_components() {
    let base = tempfile::tempdir().expect("temporary base should exist");

    assert!(
        zoi::utils::expand_placeholders(
            "${pkgstore}/../outside",
            base.path(),
            zoi::pkg::types::Scope::User
        )
        .is_err()
    );
    assert!(
        zoi::utils::expand_placeholders(
            "../outside",
            base.path(),
            zoi::pkg::types::Scope::User
        )
        .is_err()
    );
}

#[cfg(not(windows))]
#[test]
fn command_exists_should_not_interpret_shell_syntax() {
    assert!(!zoi::utils::command_exists(
        "definitely-not-a-zoi-command; true"
    ));
}

#[cfg(unix)]
#[test]
fn copy_dir_all_should_preserve_symbolic_links() {
    use std::fs;

    let source = tempfile::tempdir().expect("source directory should exist");
    let destination =
        tempfile::tempdir().expect("destination directory should exist");
    fs::write(source.path().join("target"), "zoi")
        .expect("target should be written");
    std::os::unix::fs::symlink("target", source.path().join("link"))
        .expect("link should be created");

    utils::copy_dir_all(source.path(), destination.path())
        .expect("directory should be copied");

    assert!(destination.path().join("link").is_symlink());
    assert_eq!(
        fs::read_link(destination.path().join("link"))
            .expect("link target should be readable"),
        std::path::Path::new("target")
    );
}

#[cfg(unix)]
#[test]
fn copy_dir_all_should_keep_modification_times_of_read_only_files() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    let source = tempfile::tempdir().expect("source directory should exist");
    let destination =
        tempfile::tempdir().expect("destination directory should exist");
    let file = source.path().join("generated.m4");
    fs::write(&file, "dnl generated").expect("file should be written");
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&file)
        .expect("file should open")
        .set_times(fs::FileTimes::new().set_modified(mtime))
        .expect("time should be set");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444))
        .expect("file should become read-only");

    utils::copy_dir_all(source.path(), destination.path())
        .expect("directory should be copied");

    let copied = fs::metadata(destination.path().join("generated.m4"))
        .expect("copy should exist");
    assert_eq!(copied.modified().expect("copy should have a time"), mtime);
    assert!(copied.permissions().readonly());
}

#[test]
fn state_migration_copies_the_previous_state_once_without_the_lock() {
    let dir = tempfile::tempdir().expect("temp dir");
    let previous = dir.path().join("home/.local/state/zoi");
    std::fs::create_dir_all(previous.join("pkgs")).expect("previous dirs");
    std::fs::write(previous.join("pinned.json"), "[]").expect("pins");
    std::fs::write(previous.join("pkgs/zoi.lock"), "lock").expect("record");
    std::fs::write(previous.join("pkgs/lock"), "1234").expect("store lock");
    let target = dir.path().join("var/lib/zoi/state");

    assert!(
        utils::migrate_state_dir(&previous, &target).expect("migrate"),
        "the first run copies"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("pinned.json")).expect("pins"),
        "[]"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("pkgs/zoi.lock")).expect("record"),
        "lock"
    );
    assert!(
        !target.join("pkgs/lock").exists(),
        "the store lock must not be copied"
    );
    assert!(previous.join("pinned.json").exists(), "the original stays");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("var/lib/zoi"))
        .expect("parent")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".state-"))
        .collect();
    assert!(leftovers.is_empty(), "no staging directory is left behind");

    // Later state in the target is never overwritten by a second run.
    std::fs::write(target.join("pinned.json"), "[\"new\"]").expect("update");
    assert!(!utils::migrate_state_dir(&previous, &target).expect("again"));
    assert_eq!(
        std::fs::read_to_string(target.join("pinned.json")).expect("pins"),
        "[\"new\"]"
    );
}

#[test]
fn state_migration_without_previous_state_does_nothing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("var/lib/zoi/state");
    assert!(
        !utils::migrate_state_dir(&dir.path().join("missing"), &target)
            .expect("migrate")
    );
    assert!(!target.exists(), "nothing to copy creates nothing");
}

#[test]
fn the_system_state_directory_is_under_var_lib_zoi_in_the_sysroot() {
    let _ctx = common::TestContextGuard::acquire();
    let root = tempfile::tempdir().expect("temp dir");
    common::TestContextGuard::set_sysroot(root.path().to_path_buf());
    if cfg!(target_os = "linux") {
        assert_eq!(
            utils::get_system_state_dir(),
            root.path().join("var/lib/zoi/state")
        );
    }
}

/// `${usrroot}/usr/...` expands to `/usr/...`, and under a sysroot to
/// `<sysroot>/usr/...`, never with a doubled separator.
#[cfg(unix)]
#[test]
fn usrroot_paths_expand_without_a_doubled_slash() {
    let _ctx = common::TestContextGuard::acquire();
    let store = tempfile::tempdir().expect("temp dir");
    zoi::pkg::sysroot::clear_sysroot();
    let expand = |path: &str| {
        utils::expand_placeholders(
            path,
            store.path(),
            zoi::pkg::types::Scope::System
        )
        .expect("expand")
    };
    assert_eq!(expand("${usrroot}/usr/bin/zoi"), "/usr/bin/zoi");
    assert_eq!(expand("${usrroot}"), "/");

    let root = tempfile::tempdir().expect("temp dir");
    common::TestContextGuard::set_sysroot(root.path().to_path_buf());
    assert_eq!(
        expand("${usrroot}/usr/bin/zoi"),
        format!("{}/usr/bin/zoi", root.path().display())
    );
}

#[test]
fn file_cache_rereads_a_file_rewritten_moments_ago() {
    use std::fs;

    let dir = tempfile::tempdir().expect("temporary directory should exist");
    let path = dir.path().join("value.txt");
    let cache = zoi_core::utils::FileCache::<String>::new();
    let read = || {
        cache.get_or_load(&path, || {
            fs::read_to_string(&path).map_err(|e| e.to_string())
        })
    };

    fs::write(&path, "one").expect("file should be written");
    assert_eq!(read().expect("file should be read"), "one");
    // Same length, written within the file system's timestamp granularity:
    // only the settle window tells the two versions apart.
    fs::write(&path, "two").expect("file should be written");
    assert_eq!(read().expect("file should be read"), "two");
    fs::remove_file(&path).expect("file should be removed");
    assert!(read().is_err());
}

/// Gentoo's package manager is Portage, its command `emerge`.
#[cfg(unix)]
#[test]
fn portage_is_found_by_its_command() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut ctx = common::TestContextGuard::acquire();
    let bin = tempfile::tempdir().expect("tempdir");
    ctx.set_env_var("PATH", bin.path());
    let portage = "portage".to_string();
    assert!(!utils::get_all_available_package_managers().contains(&portage));
    let emerge = bin.path().join("emerge");
    std::fs::write(&emerge, "").expect("write");
    std::fs::set_permissions(&emerge, std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    assert!(utils::get_all_available_package_managers().contains(&portage));
}

#[test]
fn a_confirmation_takes_y_and_yes() {
    for yes in ["y", "Y\n", "yes\n", " YES \r\n"] {
        assert!(utils::is_yes(yes), "{yes:?}");
    }
    for no in ["", "\n", "n", "no", "yep"] {
        assert!(!utils::is_yes(no), "{no:?}");
    }
}

/// Root's copy of a user's state leaves out what that user trusts.
#[test]
fn a_copied_state_directory_has_no_approvals() {
    let dir = tempfile::tempdir().expect("tempdir");
    let previous = dir.path().join("user");
    let target = dir.path().join("system/state");
    std::fs::create_dir_all(&previous).expect("mkdir");
    let records = ["approved-projects.json", "project-databases.json"];
    for name in records.into_iter().chain(["pinned.json"]) {
        std::fs::write(previous.join(name), "{}").expect("write");
    }
    assert!(utils::migrate_state_dir(&previous, &target).expect("migrate"));
    assert!(target.join("pinned.json").is_file());
    for name in records {
        assert!(!target.join(name).exists(), "{name}");
        assert!(previous.join(name).is_file(), "{name} stays the user's");
    }
}
