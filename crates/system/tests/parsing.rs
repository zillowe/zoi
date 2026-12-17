//! Integration coverage for `system.lua` parsing.
use std::io::Write;

use tempfile::NamedTempFile;
use zoi_system::config::load_system_lua;

#[test]
fn test_system_lua_parsing() {
    let mut file = NamedTempFile::new().expect("temp file");
    let content = r#"
system({
    hostname = "test-host",
    timezone = "UTC",
    locale = "en_US.UTF-8",
})

packages({
    "@core/bash",
    "@main/vim",
})

services({
    sshd = { enable = true },
    nginx = { enable = false },
})

filesystems({
    {
        device = "/dev/sda1",
        mount = "/",
        type = "ext4",
        options = "noatime",
    },
})
"#;
    file.write_all(content.as_bytes()).expect("write");

    let config = load_system_lua(file.path()).expect("parse");

    assert_eq!(config.system.hostname, Some("test-host".to_string()));
    assert_eq!(config.system.timezone, Some("UTC".to_string()));
    assert_eq!(config.packages.len(), 2);
    assert_eq!(config.packages.first().expect("one package"), "@core/bash");
    assert!(config.services.get("sshd").expect("sshd entry").enable);
    assert!(!config.services.get("nginx").expect("nginx entry").enable);
    assert_eq!(config.filesystems.len(), 1);
    let fs = config.filesystems.first().expect("one filesystem");
    assert_eq!(fs.device, "/dev/sda1");
}

#[test]
fn unified_kernel_images_are_a_bootloader_setting() {
    let mut file = NamedTempFile::new().expect("temp file");
    file.write_all(b"bootloader({ type = \"systemd-boot\", uki = true })\n")
        .expect("write");
    let config = load_system_lua(file.path()).expect("parse");
    assert!(config.bootloader.expect("bootloader block").uki);
}

#[test]
fn bootloader_type_is_optional() {
    let mut file = NamedTempFile::new().expect("temp file");
    file.write_all(b"bootloader({ timeout = 5, efi_dir = \"/efi\" })\n")
        .expect("write");
    let config = load_system_lua(file.path()).expect("parse");
    let boot = config.bootloader.expect("bootloader block");
    // Empty means: detect it.
    assert_eq!(boot.boot_type, "");
    assert_eq!(boot.timeout, Some(5));
    assert_eq!(boot.efi_dir.as_deref(), Some("/efi"));
    assert!(!boot.uki, "unified kernel images are off unless asked for");
    // The source is kept, to be saved with the generation.
    assert!(config.source.expect("source").contains("bootloader"));
}
