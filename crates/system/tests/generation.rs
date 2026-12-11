//! Integration coverage for system generation records.
use std::fs;

use tempfile::tempdir;
use zoi_system::generation::GenerationManager;

#[test]
fn test_generation_management() {
    let dir = tempdir().expect("temp dir");
    let gen_root = dir.path().join("generations");
    fs::create_dir_all(&gen_root).expect("create store");

    let manager = GenerationManager { root: gen_root };

    // Initial state
    let gens = manager.list_generations().expect("list");
    assert_eq!(gens.len(), 0);

    // Create first generation
    let id1 = manager
        .create_generation(vec!["@core/bash".to_string()])
        .expect("create first generation");
    assert_eq!(id1, 1);

    let gens = manager.list_generations().expect("list");
    assert_eq!(gens.len(), 1);
    let first = gens.first().expect("one generation");
    assert_eq!(first.id, 1);
    assert_eq!(first.packages.first().expect("one package"), "@core/bash");

    // Create second generation
    let id2 = manager
        .create_generation(vec![
            "@core/bash".to_string(),
            "@main/vim".to_string(),
        ])
        .expect("create second generation");
    assert_eq!(id2, 2);

    let gens = manager.list_generations().expect("list");
    assert_eq!(gens.len(), 2);
    let second = gens.get(1).expect("two generations");
    assert_eq!(second.id, 2);
}

#[test]
fn the_active_generation_marker_is_written_next_to_the_generations() {
    // `zoi system distro build` records the first generation of a target
    // root. Its marker used to land in the build host's /var/lib/zoi, so the
    // booted system reported no active generation.
    let target = tempdir().expect("temp dir");
    let gen_root = target.path().join("var/lib/zoi/generations");
    let manager = GenerationManager::with_root(gen_root).expect("store");

    let id = manager
        .create_generation(vec!["@core/parlex".to_string()])
        .expect("create generation");
    manager.activate_generation(id).expect("activate");

    let link = target.path().join("var/lib/zoi/pkgs/view/current");
    assert_eq!(manager.current_link(), link);
    assert_eq!(
        fs::read_link(&link).expect("marker is a symlink"),
        std::path::Path::new("../../generations/1"),
        "the link must be relative so it resolves inside the booted root"
    );
    assert!(link.join("generation.json").is_file(), "link resolves");
    assert_eq!(manager.get_current_generation_id().expect("read"), Some(1));
}

#[test]
fn generation_records_written_with_chrono_timestamps_still_load() {
    // Zoi up to 1.29.22 wrote `created_at` with chrono, as an RFC 3339 time
    // with a `+00:00` offset; jiff writes `Z`. Both must load.
    let dir = tempdir().expect("temp dir");
    let gen_root = dir.path().join("generations");
    fs::create_dir_all(gen_root.join("1")).expect("create record dir");
    fs::write(
        gen_root.join("1/generation.json"),
        r#"{
  "id": 1,
  "created_at": "2026-11-27T18:14:38.495637735+00:00",
  "packages": ["@core/parlex"]
}"#
    )
    .expect("write record");
    let manager = GenerationManager::with_root(gen_root).expect("store");

    let gens = manager.list_generations().expect("list");
    let first = gens.first().expect("one generation");
    assert_eq!(
        first.created_at.as_millisecond(),
        1_795_803_278_495,
        "the old timestamp must keep its instant"
    );
    assert!(!first.pinned);

    let id = manager
        .create_generation(vec!["@core/base".to_string()])
        .expect("create");
    let written = fs::read_to_string(
        manager.root.join(id.to_string()).join("generation.json")
    )
    .expect("read new record");
    assert!(
        written.contains("Z\""),
        "new records use jiff's UTC form: {written}"
    );
}

#[test]
fn generations_record_every_transaction_and_their_configuration() {
    let target = tempdir().expect("temp dir");
    let manager = GenerationManager::with_root(
        target.path().join("var/lib/zoi/generations")
    )
    .expect("store");
    assert_eq!(manager.system_root(), target.path());

    let mut config = zoi_system::config::SystemConfig::default();
    config.system.kernel_params = Some("quiet".to_string());
    config.source = Some("system({ kernel_params = \"quiet\" })\n".to_string());
    let id = manager
        .record_generation(
            vec!["@core/parlex".to_string()],
            vec!["first".to_string(), "second".to_string()],
            Some(&config)
        )
        .expect("record");

    let generation = manager.read_generation(id).expect("read");
    assert_eq!(generation.transactions(), vec!["first", "second"]);
    // The last one is still in `transaction_id` for older readers.
    assert_eq!(generation.transaction_id.as_deref(), Some("second"));
    assert!(!generation.rolled_back);

    let saved = manager.generation_config(id).expect("config saved");
    assert_eq!(saved.system.kernel_params.as_deref(), Some("quiet"));
    let source = fs::read_to_string(
        manager.root.join(id.to_string()).join("system.lua")
    )
    .expect("source saved");
    assert!(source.contains("kernel_params"));

    manager.mark_rolled_back(id).expect("mark");
    assert!(manager.read_generation(id).expect("read").rolled_back);
}

#[test]
fn a_store_outside_a_system_root_belongs_to_the_running_system() {
    let dir = tempdir().expect("temp dir");
    let manager = GenerationManager {
        root: dir.path().join("generations")
    };
    assert_eq!(manager.system_root(), std::path::PathBuf::from("/"));
    let live = GenerationManager {
        root: std::path::PathBuf::from("/var/lib/zoi/generations")
    };
    assert_eq!(live.system_root(), std::path::PathBuf::from("/"));
}

/// A generation's state is the snapshot taken just before the next
/// generation was applied.
#[test]
fn the_snapshot_of_a_generation_is_the_one_before_the_next() {
    let dir = tempdir().expect("temp dir");
    let manager = GenerationManager {
        root: dir.path().join("generations")
    };
    fs::create_dir_all(&manager.root).expect("create store");
    let first = manager.create_generation(Vec::new()).expect("first");
    let second = manager.create_generation(Vec::new()).expect("second");
    let third = manager.create_generation(Vec::new()).expect("third");

    // Nothing recorded yet.
    assert!(manager.snapshot_of(first).is_err());

    manager.set_snapshot(second, 7).expect("record");
    assert_eq!(manager.snapshot_of(first).expect("snapshot"), 7);
    assert_eq!(
        manager.read_generation(second).expect("read").snapshot,
        Some(7)
    );
    // The generation after `second` has none: no snapshot holds `second`,
    // and the one before `third` is not taken for it.
    assert!(manager.snapshot_of(second).is_err());
    manager.set_snapshot(third, 9).expect("record");
    assert_eq!(manager.snapshot_of(second).expect("snapshot"), 9);
    assert!(
        manager.snapshot_of(third).is_err(),
        "nothing after the last"
    );
    assert!(manager.snapshot_of(42).is_err(), "no such generation");
}
