//! Integration tests for Linux-specific sandboxing.

#![cfg(target_os = "linux")]
use std::path::Path;

use anyhow::Result;
use zoi::pkg::types::SandboxConfig;

mod common;

fn bwrap_exists() -> bool {
    std::process::Command::new("bwrap")
        .arg("--version")
        .output()
        .is_ok()
}

#[test]
fn test_sandbox_disabled() -> Result<()> {
    let config = SandboxConfig {
        enabled: false,
        ..Default::default()
    };

    let cmd = zoi::pkg::sandbox::wrap_command(
        Path::new("echo"),
        &["hello".to_string()],
        &config,
        Path::new("/tmp")
    )?;

    assert_eq!(cmd.get_program(), "echo");
    Ok(())
}

#[test]
fn test_sandbox_network_isolation() -> Result<()> {
    if !bwrap_exists() {
        println!("Skipping test: bwrap not installed");
        return Ok(());
    }

    let config = SandboxConfig {
        enabled: true,
        network: false,
        system: true,
        ..Default::default()
    };

    let mut cmd = zoi::pkg::sandbox::wrap_command(
        Path::new("/bin/ping"),
        &["-c".to_string(), "1".to_string(), "1.1.1.1".to_string()],
        &config,
        Path::new("/tmp")
    )?;

    let status = cmd.status()?;
    assert!(!status.success());

    Ok(())
}

#[test]
fn test_sandbox_system_isolation() -> Result<()> {
    if !bwrap_exists() {
        println!("Skipping test: bwrap not installed");
        return Ok(());
    }

    let config = SandboxConfig {
        enabled: true,
        system: false,
        ..Default::default()
    };

    let mut cmd = zoi::pkg::sandbox::wrap_command(
        Path::new("/usr/bin/env"),
        &[],
        &config,
        Path::new("/tmp")
    )?;

    let status = cmd.status();
    assert!(status.is_err() || !status.expect("unwrap failed").success());

    Ok(())
}

#[test]
fn test_sandbox_tmpfs_isolation() -> Result<()> {
    if !bwrap_exists() {
        println!("Skipping test: bwrap not installed");
        return Ok(());
    }

    let config = SandboxConfig {
        enabled: true,
        system: true,
        ..Default::default()
    };

    let host_tmp_file = "/tmp/zoi_sandbox_test_file";
    std::fs::write(host_tmp_file, "secret")?;

    let mut cmd = zoi::pkg::sandbox::wrap_command(
        Path::new("/bin/cat"),
        &[host_tmp_file.to_string()],
        &config,
        Path::new("/opt")
    )?;

    let output = cmd.output()?;

    let _ = std::fs::remove_file(host_tmp_file);

    assert!(!output.status.success());

    Ok(())
}

#[test]
fn test_sandbox_env_passthrough() -> Result<()> {
    if !bwrap_exists() {
        println!("Skipping test: bwrap not installed");
        return Ok(());
    }

    // SAFETY: This is a test environment where we ensure thread safety.
    unsafe {
        std::env::set_var("ZOI_TEST_PASSTHROUGH_ENV", "passthrough_value");
    }

    // A neutral name: secret-looking names (TOKEN, SECRET, ...) are never
    // forwarded, which `sandbox_hardening.rs` covers.
    let config = SandboxConfig {
        enabled: true,
        system: true,
        env: vec!["ZOI_TEST_PASSTHROUGH_ENV".to_string()],
        ..Default::default()
    };

    let mut cmd = zoi::pkg::sandbox::wrap_command(
        Path::new("/usr/bin/env"),
        &[],
        &config,
        Path::new("/opt")
    )?;

    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(stdout.contains("ZOI_TEST_PASSTHROUGH_ENV=passthrough_value"));

    // SAFETY: Cleaning up the environment variable in a test.
    unsafe {
        std::env::remove_var("ZOI_TEST_PASSTHROUGH_ENV");
    }

    Ok(())
}

/// The address of the session's bus is not handed on: it may be one that a
/// program with the network can reach.
#[test]
fn test_sandbox_hides_the_session_bus() -> Result<()> {
    if !bwrap_exists() {
        println!("Skipping test: bwrap not installed");
        return Ok(());
    }
    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("DBUS_SESSION_BUS_ADDRESS", "unix:abstract=/tmp/dbus-x");
    ctx.set_env_var("DBUS_SYSTEM_BUS_ADDRESS", "unix:abstract=/tmp/dbus-y");
    let config = SandboxConfig {
        enabled: true,
        system: true,
        network: true,
        ..Default::default()
    };
    let output = zoi::pkg::sandbox::wrap_command(
        Path::new("/usr/bin/env"),
        &[],
        &config,
        Path::new("/opt")
    )?
    .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("PATH="), "{stdout}");
    assert!(!stdout.contains("DBUS_"), "{stdout}");
    Ok(())
}
