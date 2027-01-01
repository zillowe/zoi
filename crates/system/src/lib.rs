//! `ZoiOS` system-management primitives.
//!
//! This crate holds everything the privileged side of Zoi needs: declarative
//! account reconciliation, the kernel and bootloader pipeline, system
//! generations, the daemon protocol, and machine-local secrets.
//!
//! It is deliberately free of CLI concerns. The `zoi system` commands and the
//! `zoid` daemon are both thin layers over the functions here, which is what
//! lets the same code serve a live root and a sysroot being assembled during
//! `zoi system distro build`.
//!
//! It only manages `ZoiOS`; it builds elsewhere because the `zoi` command
//! shares its types. The tests that lay out a system in a directory therefore
//! only run on Unix.

#[macro_use]
extern crate zoi_core;

/// Declarative account reconciliation for `system.lua`.
pub mod account;
pub mod apply;
pub mod boot;
/// Whether a configuration would break the system.
pub mod check;
#[cfg(unix)]
/// Client side of the `zoid` daemon protocol.
pub mod client;
/// Parsed configuration.
pub mod config;
/// Bootstrapping a distribution onto a target root.
pub mod distro;
mod dkms;
/// The DNS servers of `system({ dns = ... })`.
pub mod dns;
/// Early boot.
pub mod early_boot;
/// Changing `system.lua` and `home.lua` in place.
pub mod edit;
/// Copies of the EFI system partition on other disks.
pub mod esp_copies;
/// Updates of the devices' own firmware, through fwupd.
#[cfg(target_os = "linux")]
pub mod firmware;
/// Generation this record belongs to.
pub mod generation;
/// Home directory path.
pub mod home;
#[cfg(target_os = "linux")]
mod initramfs_scan;
pub mod kernel;
pub mod limine;
#[cfg(target_os = "linux")]
pub mod livepatch;
pub mod machine;
pub mod menu_check;
/// Mount point.
pub mod mount;
/// Offline updates (systemd's `system-update.target`): the files zoid and
/// `zoi helper offline-update` share.
pub mod offline;
pub mod plan;
/// The `zoid` daemon protocol.
pub mod protocol;
/// Whether changed packages need a reboot, and `/run/reboot-required`.
pub mod reboot;
/// Announcing a new version of the distribution (os-release's
/// `VERSION_ID`) after the update that brought it.
pub mod release;
/// Checking and repairing what a system starts with.
pub mod repair;
/// Machine-local secret handling.
pub mod secret;
pub mod secure_boot;
pub mod security;
/// Enabling and disabling system services.
pub mod service;
/// Hostname, time zone, locales, keyboard, clock sync, networking and
/// fstab from `system.lua`.
pub mod settings;
pub mod shim;
pub mod snapshot;
#[cfg(target_os = "linux")]
pub mod snapshot_files;
mod snapshot_menu;
pub mod steps;
pub mod tailscale;
/// Unified kernel images.
pub mod uki;
mod unchanged;
