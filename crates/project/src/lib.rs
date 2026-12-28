//! Project management and configuration for Zoi.
//!
//! This crate handles project-level operations, including loading
//! configurations, managing environments, executing tasks, and handling
//! lockfiles.

#[macro_use]
extern crate zoi_core;

/// Project configuration loading and structures.
pub mod config;
/// Editing the packages declared in `zoi.lua`.
mod edit;
/// Environment setup and management.
pub mod environment;
/// Command execution logic.
pub mod executor;
/// Repository imports declared by project configuration.
pub mod imports;
/// Lockfile management and frozen package definitions.
pub mod lockfile;
/// Lua-based configuration parsing.
pub mod lua_config;
/// Task runner and dependency resolution.
pub mod runner;
/// Projects the user approved with `zoi env allow`.
pub mod trust;
/// Project verification and health checks.
pub mod verify;
