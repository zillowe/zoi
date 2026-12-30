//! Zoi package management, building, and registry operations.
//!
//! This crate provides the core logic for creating, building, and managing Zoi
//! packages and registries. It handles the lifecycle of a package from its
//! `.pkg.lua` definition to a distributable `.zpa` or `.zsa` archive.

#[macro_use]
extern crate zoi_core;

/// Shared-library compatibility between two builds of a package.
pub mod abi;
/// Writing archives without leaving a broken one behind.
mod archive;
/// Shared libraries and pkg-config packages a build provides and needs.
pub mod autodeps;
/// Package build orchestration.
pub mod build;
/// Source bundling into `.zsa` archives.
pub mod bundle;
/// Linux isolation using Bubblewrap.
pub mod bwrap;
/// Delta generation and application for package archives.
pub mod delta;
/// What is in a delta.
mod delta_bundle;
/// Containerized builds using Docker.
pub mod docker;
/// Package health and metadata validation.
pub mod doctor;
/// System-wide environment health checks.
pub mod doctor_system;
/// Default compiler and linker flags for package builds.
pub mod flags;
/// LSP support for package development.
pub mod init_lsp;
/// What a delta is applied to: an archive, or an installed build.
pub mod installed_base;
/// The output of sandboxed and containerized builds.
mod isolated;
/// Quality checks on built package archives (`zoi package lint`).
pub mod lint;
/// File pooling and deduplication for package archives.
pub mod pool;
/// Which file of an older build a new one comes from.
mod predecessor;
/// Registry management and metadata generation.
pub mod registry;
/// ELF binary relocation for portability.
pub mod relocate;
/// Temporary directories of builds, reclaimed when a build is killed.
pub mod scratch;
/// The date of a build's sources (`SOURCE_DATE_EPOCH`).
pub mod source_date;
/// Declarative recipe sources: fetching, verifying and placing them.
pub mod sources;
/// Build-time ELF stripping and debug-information splitting.
pub mod strip;
