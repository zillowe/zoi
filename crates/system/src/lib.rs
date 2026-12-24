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
/// Declarative account reconciliation for `system.lua`.
pub mod account;
pub mod apply;
pub mod boot;
#[cfg(unix)]
/// Client side of the `zoid` daemon protocol.
pub mod client;
/// Parsed configuration.
pub mod config;
/// Bootstrapping a distribution onto a target root.
pub mod distro;
/// The DNS servers of `system({ dns = ... })`.
pub mod dns;
/// Early boot.
pub mod early_boot;
/// Changing `system.lua` and `home.lua` in place.
pub mod edit;
/// Generation this record belongs to.
pub mod generation;
/// Home directory path.
pub mod home;
pub mod kernel;
pub mod limine;
#[cfg(target_os = "linux")]
pub mod livepatch;
/// Mount point.
pub mod mount;
/// Offline updates (systemd's `system-update.target`): the files zoid and
/// `zoi helper offline-update` share.
pub mod offline;
/// The `zoid` daemon protocol.
pub mod protocol;
/// Whether changed packages need a reboot, and `/run/reboot-required`.
pub mod reboot;
/// Announcing a new version of the distribution (os-release's
/// `VERSION_ID`) after the update that brought it.
pub mod release;
/// Machine-local secret handling.
pub mod secret;
pub mod secure_boot;
pub mod security;
/// Enabling and disabling system services.
pub mod service;
/// Hostname, time zone, locales, keyboard, clock sync, networking and
/// fstab from `system.lua`.
pub mod settings;
pub mod snapshot;
/// Unified kernel images.
pub mod uki;
