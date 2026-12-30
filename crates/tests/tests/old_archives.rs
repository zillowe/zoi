//! After an update, the cached archives of earlier builds are deleted.

use std::fs;

use crate::common::registry::{
    Build, Registry, archive_cache, empty_cache, install, update, version_of
};

mod common;

/// The archives in the cache, as `name-version` or `name-version.sub`, sorted.
fn cached() -> Vec<String> {
    let platform = zoi_core::utils::get_platform().expect("platform");
    let mut found: Vec<String> = fs::read_dir(archive_cache())
        .expect("cache")
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| {
            let name = name.strip_suffix(".zpa")?;
            Some(name.replace(&format!("-1-{platform}"), ""))
        })
        .collect();
    found.sort();
    found
}

/// Sets the user's configuration `change`.
fn configure(change: impl Fn(&mut zoi_core::types::Config)) {
    let mut config = zoi_core::config::read_user_config().expect("config");
    change(&mut config);
    zoi_core::config::write_user_config(&config).expect("write");
}

/// Publishes `name` (or `name:sub`) at `version` with a delta-free archive.
fn release(registry: &Registry, name: &str, version: &str) {
    registry.release(name, version, Build::default());
    registry.index();
}

/// A registry for this root, whose cache is empty.
fn registry() -> Registry {
    let registry = Registry::for_root(false);
    empty_cache();
    registry
}

#[test]
fn an_update_deletes_the_archives_before() {
    let registry = registry();
    for name in ["foo", "foo-bar"] {
        release(&registry, name, "1.0");
    }
    install(&["foo", "foo-bar"]).expect("install");
    assert_eq!(cached(), ["foo-1.0", "foo-bar-1.0"]);
    // Older ones, that an earlier Zoi left.
    let old = registry.cached("foo", "0.9");
    fs::write(&old, "old").expect("write");
    let notes = ["hash", "sig", "files", "size", "deps", "rebuilt"]
        .map(|note| format!("{}.{note}", old.display()));
    for note in &notes {
        fs::write(note, "note").expect("write");
    }
    release(&registry, "foo", "1.1");
    update(&[]).expect("update");
    assert_eq!(version_of("foo").as_deref(), Some("1.1"));
    assert_eq!(cached(), ["foo-1.1", "foo-bar-1.0"]);
    for note in &notes {
        assert!(!std::path::Path::new(note).exists(), "{note}");
    }
    let hash = registry.cached("foo", "1.1").with_extension("zpa.hash");
    assert!(hash.is_file());
}

#[test]
fn nothing_is_deleted_when_it_is_turned_off_or_for_another_root() {
    for elsewhere in [false, true] {
        let registry = Registry::for_root(elsewhere);
        empty_cache();
        if !elsewhere {
            configure(|config| config.clean_old_archives = false);
        }
        release(&registry, "foo", "1.0");
        install(&["foo"]).expect("install");
        release(&registry, "foo", "1.1");
        update(&[]).expect("update");
        assert_eq!(cached(), ["foo-1.0", "foo-1.1"]);
    }
}

#[test]
fn what_a_rollback_needs_is_kept() {
    let registry = registry();
    // Of a package with files outside the store, taking it back installs the
    // archive again.
    for version in ["1.0", "1.1", "1.2"] {
        let build = Build {
            files: &[("${usrhome}/bin/foo", version)],
            ..Build::default()
        };
        registry.release("foo", version, build);
        registry.index();
        if version == "1.0" {
            install(&["foo"]).expect("install");
        } else {
            update(&[]).expect("update");
        }
    }
    assert_eq!(cached(), ["foo-1.1", "foo-1.2"]);

    zoi::cmd::transaction::undo(None, false, true).expect("undo");
    assert_eq!(version_of("foo").as_deref(), Some("1.1"));
    // The installed one, and newer ones.
    assert_eq!(cached(), ["foo-1.1", "foo-1.2"]);

    configure(|config| config.rollback_enabled = false);
    update(&[]).expect("update");
    assert_eq!(version_of("foo").as_deref(), Some("1.2"));
    assert_eq!(cached(), ["foo-1.2"]);
}

#[test]
fn a_downgrade_keeps_what_is_installed() {
    let registry = registry();
    release(&registry, "foo", "1.0");
    release(&registry, "foo", "1.1");
    install(&["foo"]).expect("install");
    install(&["foo@1.0"]).expect("downgrade");
    assert_eq!(version_of("foo").as_deref(), Some("1.0"));
    assert_eq!(cached(), ["foo-1.0", "foo-1.1"]);
}

#[test]
fn an_archive_that_was_added_stays() {
    let registry = registry();
    release(&registry, "foo", "1.0");
    zoi::cmd::cache::add(&[registry.archive("foo", "1.0")]).expect("add");
    install(&["foo"]).expect("install");
    release(&registry, "foo", "1.1");
    update(&[]).expect("update");
    assert_eq!(cached(), ["foo-1.0", "foo-1.1"]);
}

#[test]
fn a_set_of_archives_is_left_alone() {
    let registry = registry();
    release(&registry, "foo", "1.0");
    install(&["foo"]).expect("install");
    release(&registry, "foo", "1.1");
    common::TestContextGuard::set_pkg_dirs(vec![archive_cache()]);
    update(&[]).expect("update");
    assert_eq!(cached(), ["foo-1.0", "foo-1.1"]);
}

#[test]
fn the_parts_of_a_split_package_are_told_apart() {
    let build = Build {
        fields: "sub_packages = { 'main', 'libs' }, main_subs = { 'main' },",
        ..Build::default()
    };
    let registry = registry();
    let publish = |version| {
        registry.push("foo", version, build);
        for part in ["foo:main", "foo:libs"] {
            registry.publish(part, version, build);
        }
        registry.index();
    };
    publish("1.0");
    install(&["foo:main"]).expect("install");
    // Not installed, but downloaded once.
    let libs = registry.cached("foo:libs", "1.0");
    fs::copy(registry.archive("foo:libs", "1.0"), &libs).expect("copy");
    fs::write(format!("{}.hash", libs.display()), "note").expect("write");
    publish("1.1");
    update(&[]).expect("update");
    assert_eq!(cached(), ["foo-1.0.libs", "foo-1.1.main"]);
}
