//! Core logic and types for Zoi.
//!
//! This crate contains the foundational building blocks for Zoi, including:
//! - Configuration management and policy enforcement.
//! - Package and dependency models.
//! - PGP signature verification.
//! - Hash calculations and cache management.
//! - Sysroot and path utilities.

// Linked only for its `vendored` feature: Sequoia (PGP) uses OpenSSL, and
// this builds it into Zoi on every platform. (git2's `vendored-openssl`
// covers only the Unix targets where libgit2 uses OpenSSL.)
use openssl as _;

// First: the other modules print with its macros.
#[macro_use]
pub mod screen;

/// The users and groups of the system that is installed into.
pub mod accounts;
/// The known security problems that are accepted.
pub mod advisories;
/// Built-in package definitions and resources.
pub mod alternatives;
/// Replacing files in one step.
pub mod atomic;
/// Dependencies detected from built files (shared libraries, pkg-config).
pub mod autodeps;
pub mod builtin;
/// Cache management for archives and package definitions.
pub mod cache;
/// File capabilities, as recipes name them and the kernel keeps them.
pub mod capabilities;
/// Configuration management and policy enforcement.
pub mod config;
pub mod config_settings;
/// Where the delta of a package archive is, and who can apply it.
pub mod delta;
/// Dependency resolution and management.
pub mod dependency;
/// Resumable HTTP downloads with progress reporting.
pub mod download;
/// Symbol versions ELF files need and libraries provide.
pub mod elf_versions;
/// Management of frozen/locked package states.
pub mod frozen;
/// Running git in a directory Zoi means, not the one a git hook names.
pub mod git;
/// Hash calculation and verification.
pub mod hash;
/// Which command this is, and who started it.
pub mod invocation;
/// Lock file management.
pub mod lock;
/// How much memory the machine has free.
pub mod memory;
/// Offline mode support and utilities.
pub mod offline;
/// Files an install may overwrite although they are not its own.
pub mod overwrite;
/// PGP signature verification.
pub mod pgp;
/// Package pinning management.
pub mod pin;
/// Package directory management.
pub mod pkgdir;
/// Programs that must finish, and being asked to stop.
pub mod process;
pub mod progress;
/// Projects the user approved, and project databases the user synced.
pub mod project_trust;
/// Files a registry publishes outside its tree, by their digest.
pub mod published_file;
/// Transaction recording and playback.
pub mod recorder;
/// Asking a server again when a small request failed.
pub mod retry;
/// `SELinux` labels for installed files.
pub mod selinux;
/// Background services of packages, on systemd, OpenRC, launchd and
/// Windows.
pub mod service;
/// Values that are shared until they are changed.
pub mod shared;
/// The startup files of shells, where `PATH` is set.
pub mod shell_profile;
/// Declarative upstream sources of recipes.
pub mod source;
/// Full disks.
pub mod space;
/// Sysroot and installation path management.
pub mod sysroot;
/// Entries in the systemd journal about what was changed.
pub mod system_journal;
/// The log file of a package transaction.
pub mod transaction_log;
/// Core types used across the codebase.
pub mod types;
/// The umask while the system is changed.
pub mod umask;
/// Package upgrade logic.
pub mod upgrade;
/// General utility functions.
pub mod utils;
/// Ordering of full package versions (`[epoch_]version-revision`).
pub mod version;
/// Directories that belong to one running process each.
pub mod work_dir;
/// Changing a YAML file without losing its comments.
pub mod yaml_edit;
