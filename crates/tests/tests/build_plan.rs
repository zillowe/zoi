//! The filesystems part of the `zoi system distro build` plan.

use zoi::cmd::system::build_plan_filesystems;
use zoi_system::config::{FilesystemConfig, SystemConfig};

#[test]
fn an_image_without_filesystems_gets_a_note_instead_of_an_empty_table() {
    let plan = build_plan_filesystems(&SystemConfig::default());
    assert!(plan.contains("No filesystems declared"), "{plan}");
    assert!(!plan.contains("Mount Point"), "no empty table: {plan}");
}

#[test]
fn declared_filesystems_are_listed() {
    let config = SystemConfig {
        filesystems: vec![FilesystemConfig {
            device: "LABEL=parlex".to_string(),
            mount: "/".to_string(),
            fs_type: "ext4".to_string(),
            options: None
        }],
        ..SystemConfig::default()
    };
    let plan = build_plan_filesystems(&config);
    assert!(plan.contains("LABEL=parlex"), "{plan}");
    assert!(plan.contains("ext4"), "{plan}");
    assert!(plan.contains("defaults"), "options default to defaults");
}
