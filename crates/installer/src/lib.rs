//! zoios-installer: a guided installer for `ZoiOS` distributions.
//!
//! Like archinstall for Arch Linux, it asks for the disk layout, bootloader,
//! accounts, network and packages in a menu (or reads them from a saved
//! configuration), then installs: it partitions and formats, writes the new
//! system's `system.lua`, runs `zoi system distro build` into the mounted
//! target and installs the bootloader. What it installs is no part of it: a
//! `ZoiOS` distribution describes itself in a YAML file ([`distro`]).
//!
//! The modules are usable on their own, to script an installation.

#[macro_use]
extern crate zoi_core;

/// Finding the answers on a USB stick or the kernel command line.
pub mod answers;
/// Logging a user in when the computer starts.
pub mod autologin;
/// Installing beside other systems, into a disk's free space.
pub mod beside;
/// The new system's bootloader, initramfs and kernel command line.
pub mod boot;
/// What a starting system shows.
pub mod boot_screen;
/// Closing what an installation that stopped left open.
pub mod cleanup;
/// The installation's configuration and credentials.
pub mod config;
/// Disks: listing, laying out, reading a mounted layout.
pub mod disk;
/// Checks of a disk layout: room for swap, thin LVM, encryption, the ESP.
pub mod disk_checks;
/// Names of disks that stay the same.
pub mod diskname;
/// The distribution being installed.
pub mod distro;
/// Joining an Active Directory domain.
pub mod domain;
/// Firmware and kernel modules from a USB stick.
pub mod drivers;
/// Leaving the first user to the first start.
pub mod first_boot;
/// The time zone, asked from the network.
pub mod geo;
/// Guessing the keymap and a host name.
pub mod guess;
/// What the machine is: UEFI or BIOS, firmware, Wi-Fi.
pub mod hardening;
pub mod hardware;
/// The installation itself.
pub mod install;
/// Packages added to the live system for a choice.
pub mod live_packages;
pub mod machine;
/// Partitioning by hand in cfdisk, and giving the partitions a use.
pub mod manual;
/// Disks on the network.
pub mod netdisk;
/// VLANs, bonds, bridges and the proxy.
pub mod netlink;
/// Installing offline, from a package set on a volume.
pub mod offline;
/// Drives that encrypt themselves (OPAL).
pub mod opal;
/// GPT partition types.
pub mod parttype;
/// The recovery key of the encrypted disks.
pub mod recovery;
/// Installing again over an old system, keeping `/home`.
pub mod reinstall;
/// Sending the log to another machine.
pub mod remote_log;
/// Saving the log to a USB drive when an installation stopped.
pub mod report;
/// What an installation needs of the machine.
pub mod requirements;
/// What an installation will do, and the checks before it starts.
pub mod review;
/// Running (or showing, in a dry run) the installation's steps.
pub mod run;
/// Encrypting a saved credentials file with a password.
pub mod seal;
/// UEFI Secure Boot: the owner's keys, enrolled and signing the boot chain.
pub mod secureboot;
/// The known security problems of the packages to install.
pub mod security;
/// Shrinking a partition to make room.
pub mod shrink;
/// `/` on Stratis.
pub mod stratis;
/// How strong a password is.
pub mod strength;
/// The new system's `system.lua`.
pub mod system_lua;
pub mod tailscale;
/// The guided, menu-driven installer.
pub mod tui;
/// A newer installer from a USB stick.
pub mod updates;
/// `/` on ZFS.
pub mod zfs;
