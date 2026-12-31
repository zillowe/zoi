//! This module contains the implementations for all Zoi CLI commands.

/// The `about` command.
pub mod about;
pub mod alt;
/// The `audit` command.
pub mod audit;
/// The `autoremove` command.
pub mod autoremove;
/// The `cache` command.
pub mod cache;
/// The `clone` command.
pub mod clone;
/// The `command-not-found` command, run by the shells' hooks.
pub mod command_not_found;
/// The `complete` command.
pub mod complete;
/// The `config` command.
pub mod config;
/// The `create` command.
pub mod create;
/// Damaged databases.
pub(crate) mod database;
/// The `debuginfo` command.
pub mod debuginfo;
/// Changing `system.lua` and `home.lua`, for `zoi system` and `zoi home`.
pub mod declare;
/// The `dev` command.
pub mod dev;
/// The `doctor` command.
pub mod doctor;
/// The `downgrade` command.
pub mod downgrade;
/// The `download` command.
pub mod download;
/// The `env` command.
pub mod env;
/// Packages kept from `zoi exec` and `zoi shell -p`.
pub mod ephemeral;
/// The `exec` command.
pub mod exec;
/// The `extension` command.
pub mod extension;
/// Post-upgrade hooks that failed, and running them again.
pub mod failed_hooks;
/// The `files` command.
pub mod files;
/// The `system firmware` command.
pub mod firmware;
/// The `helper` command.
pub mod helper;
/// The `history` command.
pub mod history;
/// The `home` command.
pub mod home;
/// Carrying a `home.lua` out.
pub mod home_apply;
/// The line that has a shell load the variables of a `home.lua`.
mod home_shells;
/// The `info` command.
pub mod info;
/// The `init` command.
pub mod init;
/// The `install` command.
pub mod install;
/// The `installed_select` command.
pub mod installed_select;
/// The `system kernel` command.
pub mod kernel;
/// The `list` command.
pub mod list;
/// The lists of packages a command is about to change.
pub(crate) mod listing;
/// The `man` command.
pub mod man;
/// The `mark` command.
pub mod mark;
/// What recipes tell the user after an install or an update.
pub mod messages;
/// The `migrate` command.
pub mod migrate;
/// Installing from an offline package set (`--archives`).
pub mod offline_set;
/// The `owner` command.
pub mod owner;
/// The `package` command.
pub mod package;
/// Packages as JSON.
pub mod package_json;
/// The `pgp` command.
pub mod pgp;
/// The `pin` command.
pub mod pin;
/// Steps after a transaction: global hooks, alternatives, kernel pipeline.
pub mod post_transaction;
/// The `protect` and `unprotect` commands.
pub mod protect;
/// The `provides` command.
pub mod provides;
/// The `registry` command.
pub mod registry;
/// The `system repair` command.
pub mod repair;
/// The `repo` command.
pub mod repo;
/// The `rollback` command.
pub mod rollback;
/// The `run` command.
pub mod run;
/// The `search` command.
pub mod search;
/// The `service` command.
pub mod service;
/// The `shell` command.
pub mod shell;
/// The `show` command.
pub mod show;
/// Snapshots of `/` before system changes.
pub mod snapshot;
/// Comparing a snapshot of `/` and getting files back from it.
#[cfg(target_os = "linux")]
pub mod snapshot_files;
/// The `sync` command.
pub mod sync;
/// The `system` command.
pub mod system;
/// What a `system.lua` would break, said before it is applied.
pub(crate) mod system_check;
/// What `zoi system apply --dry-run` and `zoi system diff` show.
pub mod system_plan;
/// The `telemetry` command.
pub mod telemetry;
/// The `transaction` command.
pub mod transaction;
/// The `tree` command.
pub mod tree;
/// The `uninstall` command.
pub mod uninstall;
/// The `unpin` command.
pub mod unpin;
/// The `update` command.
pub mod update;
/// The login message about updates.
pub mod update_notice;
/// The `upgrade` command.
pub mod upgrade;
/// The `utils` command.
pub mod utils;
/// The `ux` command.
pub mod ux;
/// The `version` command.
pub mod version;
/// The `why` command.
pub mod why;
