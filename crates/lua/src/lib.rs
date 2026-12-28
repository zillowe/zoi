//! Lua scripting and API integration for Zoi.
//!
//! This crate provides the Lua engine and the core APIs exposed to Zoi
//! package definitions (`.pkg.lua`) and plugins. It handles the execution
//! of Lua scripts and provides a bridge between Lua and Zoi's Rust core.

#[macro_use]
extern crate zoi_core;

/// Core Lua API implementations.
pub mod api;
/// Recipe evaluations kept across runs.
mod eval_cache;
/// High-level Lua environment setup and execution functions.
pub mod functions;
/// Limits on evaluations that only read metadata.
pub mod limits;
/// Lua script parser and validator.
pub mod parser;
/// Tests of the Lua API in a full build environment.
#[cfg(test)]
mod tests;
/// What a recipe read from its host while its metadata was evaluated.
pub mod trace;
