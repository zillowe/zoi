//! A delta is applied to the installed files of the build before, so that an
//! update is small without its archive in the cache.

use std::fs;
use std::path::PathBuf;

use common::TestContextGuard;
use common::registry::{
    Build, Registry, empty_cache, install, installed, update, version_of
};

mod common;

/// The configuration file of `abc`.
const CONF: &str = "${usrhome}/etc/abc.conf";

/// A program of `abc`, outside the store.
const TOOL: &str = "${usrhome}/bin/abc-tool";

/// A build of `abc` with a configuration file and a program.
const FILES: Build<'_> = Build {
    fields: "backup = { '${usrhome}/etc/abc.conf' },",
    deps: &[],
    provides: &[],
    requires: &[],
    files: &[(CONF, "level = 1\n"), (TOOL, "a program")]
};

/// A registry with the `versions` of `abc` and the deltas between them. The
/// first is installed, and the archive cache empty.
fn with_versions(versions: &[&str], build: Build<'_>) -> Registry {
    let registry = Registry::new();
    empty_cache();
    let mut before: Option<&str> = None;
    for version in versions {
        registry.release("abc", version, build);
        if let Some(before) = before {
            registry.delta("abc", before, version);
        }
        registry.index();
        if before.is_none() {
            install(&["abc"]).expect("install");
            assert!(registry.cached("abc", version).is_file());
        }
        before = Some(version);
    }
    empty_cache();
    registry
}

/// How many of `asked` end with `ending`.
fn ending(asked: &[String], ending: &str) -> usize {
    asked.iter().filter(|name| name.ends_with(ending)).count()
}

/// Updates everything, which must download `deltas` and `archives`. `abc` is
/// at `version` then.
#[track_caller]
fn update_takes(
    registry: &Registry,
    version: &str,
    deltas: usize,
    archives: usize
) {
    registry.take_asked();
    update(&[]).expect("update");
    let asked = registry.take_asked();
    let taken = (ending(&asked, ".zbundle"), ending(&asked, ".zpa"));
    assert_eq!(taken, (deltas, archives), "{asked:?}");
    assert_eq!(version_of("abc").as_deref(), Some(version));
    // Nothing is left of making it.
    let folder = registry.cached("abc", version);
    let work = fs::read_dir(folder.parent().expect("its folder"))
        .expect("cache")
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .count();
    assert_eq!(work, 0);
}

/// How many bytes `zoi update --all --plan-json` says are downloaded, in all
/// and for its first package.
fn planned_download() -> (u64, u64) {
    let plan = zoi::cmd::update::plan_all(None, true, false).expect("a plan");
    let number = |at| {
        plan.pointer(at)
            .and_then(serde_json::Value::as_u64)
            .expect("a size")
    };
    (
        number("/totals/download_bytes"),
        number("/packages/0/download_bytes")
    )
}

/// The size of the published file of `abc` at `version` with the extension
/// `ext`.
fn size(registry: &Registry, version: &str, ext: &str) -> u64 {
    let path = registry.archive("abc", version).with_extension(ext);
    fs::metadata(path).expect("published file").len()
}

/// Where the installed `abc` has its file `dest`.
fn place(dest: &str) -> PathBuf {
    let manifest = installed("abc").expect("abc");
    let dir = zoi_resolver::local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .expect("version directory");
    zoi_core::utils::expand_placeholders(dest, &dir, manifest.scope)
        .expect("a destination")
        .into()
}

#[test]
fn an_update_without_a_cache_downloads_only_the_delta() {
    let registry = with_versions(&["1.19", "1.20"], Build::default());
    let delta = size(&registry, "1.20", "zbundle");
    assert!(delta < size(&registry, "1.20", "zpa"));
    assert_eq!(planned_download(), (delta, delta));
    update_takes(&registry, "1.20", 1, 0);
    let data = fs::read_to_string(place("${pkgstore}/share/data.txt"));
    assert_eq!(data.expect("data"), "abc 1.20");
    // What was made is as good as a downloaded archive.
    let made = registry.cached("abc", "1.20");
    let read = |path| {
        zoi_package::delta::read_manifest_and_pool(path)
            .expect("archive")
            .1
    };
    assert_eq!(read(&made), read(&registry.archive("abc", "1.20")));

    // The next one begins with what this one installed.
    empty_cache();
    registry.release("abc", "1.21", Build::default());
    registry.delta("abc", "1.20", "1.21");
    registry.index();
    update_takes(&registry, "1.21", 1, 0);
}

/// A package set is for other computers, which only know the published
/// checksum: it gets no archive that was made with a delta, and a note beside
/// one does not help it.
#[test]
fn a_set_gets_the_published_archive() {
    let registry = with_versions(&["1.19", "1.20"], Build::default());
    update_takes(&registry, "1.20", 1, 0);
    let made = registry.cached("abc", "1.20");
    let name = made.file_name().expect("name").to_string_lossy();
    let note = made.with_file_name(format!("{name}.rebuilt"));
    let forged = [&made, &note].map(|file| fs::read(file).expect("read"));
    let published =
        fs::read(registry.archive("abc", "1.20")).expect("published");
    assert_ne!(forged.first(), Some(&published));

    let set = registry.published().with_file_name("set");
    let archive = set.join(&*name);
    let download = || {
        zoi::cmd::download::run_deps(&zoi::cmd::download::DepsRequest {
            packages: vec!["@main/abc".to_string()],
            output_dir: Some(set.clone()),
            scope: Some(zoi_core::types::Scope::User),
            ..Default::default()
        })
    };
    // In the cache it is good as it is.
    registry.take_asked();
    zoi::cmd::download::run_deps(&zoi::cmd::download::DepsRequest {
        packages: vec!["@main/abc".to_string()],
        output_dir: zoi_core::cache::get_archive_cache_root().ok(),
        scope: Some(zoi_core::types::Scope::User),
        ..Default::default()
    })
    .expect("nothing to do");
    assert_eq!(ending(&registry.take_asked(), ".zpa"), 0);
    assert_eq!(fs::read(&made).ok().as_ref(), forged.first());

    TestContextGuard::set_offline(true);
    let error = download().expect_err("only the made one is here");
    assert!(format!("{error:#}").contains("with a delta"), "{error:#}");
    assert!(!archive.exists());
    TestContextGuard::set_offline(false);
    download().expect("download");
    assert_eq!(fs::read(&archive).expect("archive"), published);

    // Installed from the set, without a network.
    let uninstall = || {
        zoi_uninstall::run(
            "@main/abc",
            Some(zoi_core::types::Scope::User),
            true,
            false,
            false
        )
        .expect("uninstall");
        empty_cache();
    };
    TestContextGuard::set_offline(true);
    TestContextGuard::set_pkg_dirs(vec![set.clone()]);
    uninstall();
    install(&["abc"]).expect("install from the set");
    assert_eq!(version_of("abc").as_deref(), Some("1.20"));
    uninstall();
    for (file, bytes) in [name.to_string(), format!("{name}.rebuilt")]
        .iter()
        .zip(forged)
    {
        fs::write(set.join(file), bytes).expect("write");
    }
    let error = install(&["abc"]).expect_err("not the published one");
    assert!(
        format!("{error:#}").contains("Hash verification failed"),
        "{error:#}"
    );
    assert_eq!(version_of("abc"), None);
}

#[test]
fn deltas_are_chained_from_the_installed_build() {
    let registry = with_versions(&["1.18", "1.19", "1.20"], Build::default());
    let deltas =
        size(&registry, "1.19", "zbundle") + size(&registry, "1.20", "zbundle");
    assert_eq!(planned_download(), (deltas, deltas));
    update_takes(&registry, "1.20", 2, 0);
}

#[test]
fn a_changed_configuration_file_needs_no_archive() {
    let registry = with_versions(&["1.19", "1.20"], FILES);
    fs::write(place(CONF), "level = 2\n").expect("write");
    update_takes(&registry, "1.20", 1, 0);
    let kept = fs::read_to_string(place(CONF)).expect("read");
    assert_eq!(kept, "level = 2\n");
    // Now that it was kept as well.
    empty_cache();
    registry.release("abc", "1.21", FILES);
    registry.delta("abc", "1.20", "1.21");
    registry.index();
    update_takes(&registry, "1.21", 1, 0);
    let kept = fs::read_to_string(place(CONF)).expect("read");
    assert_eq!(kept, "level = 2\n");
}

#[test]
fn the_archive_is_downloaded_when_a_file_is_not_what_it_was() {
    // Of the same size, which only reading it tells.
    let registry = with_versions(&["1.19", "1.20"], FILES);
    fs::write(place(TOOL), "A PROGRAM").expect("write");
    update_takes(&registry, "1.20", 0, 1);
    // There can only be one at a time.
    drop(registry);

    // These are seen before, so the plan is right.
    for contents in [Some("another size"), None] {
        let registry = with_versions(&["1.19", "1.20"], FILES);
        let whole = size(&registry, "1.20", "zpa");
        fs::remove_file(place(TOOL)).expect("remove");
        if let Some(contents) = contents {
            fs::write(place(TOOL), contents).expect("write");
        }
        assert_eq!(planned_download(), (whole, whole));
        update_takes(&registry, "1.20", 0, 1);
        let tool = fs::read_to_string(place(TOOL)).expect("read");
        assert_eq!(tool, "a program");
    }
}

#[test]
fn a_cached_archive_takes_the_place_of_a_changed_build() {
    let registry = with_versions(&["1.18", "1.19"], FILES);
    fs::copy(
        registry.archive("abc", "1.18"),
        registry.cached("abc", "1.18")
    )
    .expect("copy");
    update_takes(&registry, "1.19", 1, 0);
    fs::remove_file(registry.cached("abc", "1.19")).expect("remove");
    registry.release("abc", "1.20", FILES);
    registry.delta("abc", "1.19", "1.20");
    registry.index();
    // One delta less than from the cache.
    let delta = size(&registry, "1.20", "zbundle");
    assert_eq!(planned_download(), (delta, delta));
    fs::write(place(TOOL), "A PROGRAM").expect("write");
    update_takes(&registry, "1.20", 2, 0);
}

#[test]
fn deltas_that_are_turned_off_are_not_planned() {
    let registry = with_versions(&["1.19", "1.20"], Build::default());
    let mut config = zoi_core::config::read_user_config().expect("config");
    config.max_delta_steps = 0;
    zoi_core::config::write_user_config(&config).expect("write");
    let whole = size(&registry, "1.20", "zpa");
    assert_eq!(planned_download(), (whole, whole));
    update_takes(&registry, "1.20", 0, 1);
}

#[test]
fn each_part_of_a_split_package_is_updated_with_its_own_delta() {
    let build = Build {
        fields: "sub_packages = { 'main', 'libs' }, main_subs = { 'main' },",
        ..Build::default()
    };
    let parts = ["split:main", "split:libs"];
    let registry = Registry::new();
    empty_cache();
    registry.push("split", "1.0", build);
    for part in parts {
        registry.publish(part, "1.0", build);
    }
    registry.index();
    install(&parts).expect("install");
    empty_cache();
    registry.push("split", "1.1", build);
    for part in parts {
        registry.publish(part, "1.1", build);
        registry.delta(part, "1.0", "1.1");
    }
    registry.index();
    update(&[]).expect("update");
    let asked = registry.take_asked();
    assert_eq!(ending(&asked, ".zbundle"), 2, "{asked:?}");
    assert_eq!(ending(&asked, ".zpa"), 0, "{asked:?}");
    for part in parts {
        assert_eq!(version_of(part).as_deref(), Some("1.1"), "{part}");
        assert!(registry.cached(part, "1.1").is_file(), "{part}");
    }

    // What is kept for deltas goes with the part it is of.
    let manifest = installed("split:main").expect("installed");
    let dir = zoi_resolver::local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .expect("version directory");
    let record =
        |sub| dir.join(zoi_resolver::local::archive_record_filename(Some(sub)));
    assert!(record("main").is_file() && record("libs").is_file());
    zoi_uninstall::run(
        "@main/split:libs",
        Some(zoi_core::types::Scope::User),
        true,
        false,
        false
    )
    .expect("uninstall");
    assert!(record("main").is_file() && !record("libs").exists());
}
