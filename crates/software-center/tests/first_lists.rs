//! What a user sees who has synced nothing, on a system that has the lists of
//! software: all of it, with the application catalogue. It sets the
//! environment, so it is a program of its own with one test.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::Write as _;
use std::path::Path;

use zoi_core::types::{Config, Package, Registry};
use zoi_software_center::model::Kind;
use zoi_software_center::zoi;

/// Has the registry at `tree` publish a catalogue with the application
/// `draw`.
fn publish_catalogue(tree: &Path) {
    let dir = tree.join(zoi_sync::appstream::APPSTREAM_DIR);
    fs::create_dir_all(&dir).expect("a directory");
    let mut packed =
        flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    write!(
        packed,
        "<components origin=\"z\"><component \
         type=\"desktop-application\"><id>org.example.draw</id><name>Draw</\
         name><pkgname>draw</pkgname></component></components>"
    )
    .expect("written");
    let packed = packed.finish().expect("packed");
    fs::write(dir.join("z.xml.gz"), &packed).expect("a catalogue");
    let digest = zoi_core::hash::bytes_digest(&packed);
    let pointer = serde_json::json!({
        "format": 1,
        "origin": "z",
        "catalog": {
            "path": "index/appstream/z.xml.gz",
            "sha512": digest.strip_prefix("sha512-").unwrap_or(&digest),
            "size": packed.len()
        }
    });
    fs::write(dir.join("catalog.json"), pointer.to_string())
        .expect("a pointer");
}

#[test]
fn the_systems_lists_are_enough_to_start_with() {
    let dir = tempfile::tempdir().expect("a directory");
    let (home, system) = (dir.path().join("home"), dir.path().join("system"));
    for (name, value) in [
        ("HOME", home.as_os_str()),
        ("ZOI_TEST", "1".as_ref()),
        ("ZOI_TEST_SYSTEM_DB_DIR", system.as_os_str())
    ] {
        // SAFETY: no other thread of this program runs yet.
        unsafe { std::env::set_var(name, value) };
    }
    for name in [
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "ZOI_DB_DIR"
    ] {
        // SAFETY: as above.
        unsafe { std::env::remove_var(name) };
    }
    zoi_core::config::write_user_config(&Config {
        default_registry: Some(Registry {
            handle: "z".to_string(),
            url: "https://example.invalid/z.git".to_string(),
            ..Registry::default()
        }),
        ..Config::default()
    })
    .expect("a configuration");
    let cache = dir.path().join("cache");
    let count = || {
        zoi_core::utils::invalidate_run_caches();
        let knowledge = zoi::read(&cache).expect("read");
        knowledge.sources.iter().map(|s| s.count).sum::<usize>()
    };
    // The window fetches the lists itself then.
    assert_eq!(count(), 0);

    let tree = system.join("z");
    fs::create_dir_all(&tree).expect("a registry");
    fs::write(
        tree.join("repo.yaml"),
        "name: Z\nhandle: z\ndescription: test\nrepos:\n  - name: core\n    \
         type: official\n    active: true\n"
    )
    .expect("repo.yaml");
    publish_catalogue(&tree);
    let package = Package {
        name: "draw".to_string(),
        repo: "core".to_string(),
        version: Some("1.0.0".to_string()),
        ..Package::default()
    };
    let conn = zoi_db::open_connection_in(&system, "z").expect("an index");
    zoi_db::update_package(&conn, &package, "z", None, None, None)
        .expect("an entry");
    let entry = zoi_db::IndexCacheEntry {
        path: "core/draw/draw.pkg.lua".to_string(),
        fingerprint: "1".to_string(),
        package_json: serde_json::to_string(&package).expect("JSON"),
        files: None,
        sizes: None,
        hash: None,
        name: None,
        subs: Vec::new(),
        complete: true,
        fetched_at: 0
    };
    zoi_db::store_index_cache(&conn, &[entry]).expect("an indexed recipe");
    drop(conn);

    assert_eq!(count(), 1, "nothing is left to fetch");
    assert!(zoi::fetch_catalogues(&cache), "the catalogue is");
    let knowledge = zoi::read(&cache).expect("read");
    let draw = knowledge.software.first().expect("the application");
    assert_eq!((draw.title.as_str(), draw.kind), ("Draw", Kind::App));
    let own = zoi_core::utils::get_db_base_dir(zoi_core::types::Scope::User)
        .expect("a directory");
    assert!(!own.join("z.db").exists(), "nothing looks synced");
}
