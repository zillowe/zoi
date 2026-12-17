//! Zoi package management, building, and registry operations.
//!
//! This crate provides the core logic for creating, building, and managing Zoi
//! packages and registries. It handles the lifecycle of a package from its
//! `.pkg.lua` definition to a distributable `.zpa` or `.zsa` archive.

/// Shared-library compatibility between two builds of a package.
pub mod abi;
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
/// Quality checks on built package archives (`zoi package lint`).
pub mod lint;
/// File pooling and deduplication for package archives.
pub mod pool;
/// Registry management and metadata generation.
pub mod registry;
/// ELF binary relocation for portability.
pub mod relocate;
/// Declarative recipe sources: fetching, verifying and placing them.
pub mod sources;
/// Build-time ELF stripping and debug-information splitting.
pub mod strip;
