//! Zoi installation logic.
//!
//! This crate contains the logic for installing packages, managing lockfiles,
//! and resolving dependencies.

#[macro_use]
extern crate zoi_core;

/// Installed packages a plan would break by dropping their libraries.
pub mod abi_check;
/// The users and groups packages bring.
pub mod accounts;
/// Shared rules for the trust-relevant entries of package archives.
pub mod archive_trust;
/// The modes, owners and capabilities of installed files.
pub(crate) mod attributes;
/// What follows the installation of packages that a build needs.
pub mod build_deps;
/// Dependencies a host system provides itself.
pub mod compat;
/// Module for creating package installations.
pub mod create;
/// Which deltas make an archive, and from what.
pub mod delta_plan;
/// Module for installing dependencies.
pub mod dep_install;
/// Why packages cannot be installed together, for people.
mod explain;
/// Files of other packages or the user that an install would overwrite.
pub mod file_conflicts;
/// Module for the main installer logic.
pub mod installer;
/// What an install changes, to undo it if it does not finish.
pub mod journal;
/// Which package has a library that none says it provides.
pub mod library_owner;
/// Package archives handed over as files.
pub mod local_archive;
/// Module for managing lockfiles.
pub mod lockfile;
/// Module for package manifests.
pub mod manifest;
/// The last published build of packages whose newest is not published yet.
pub mod older;
/// Which packages of a transaction need not wait for their dependencies.
pub mod order;
/// Downloading, verifying and installing packages as one pipeline.
pub mod pipeline;
/// Module for package installation logic.
pub mod pkg_install;
/// Module for installation plans.
pub mod plan;
/// Module for handling prebuilt packages.
pub mod prebuilt;
/// Module for preflight checks.
pub mod preflight;
/// Private installs of `ZoiOS`-only libraries on other systems.
pub mod private_lib;
/// Module for the `PubGrub` dependency resolver.
pub mod pubgrub;
/// Falling back to a package's last published build in `--pure` sysroots.
pub mod published;
/// What the installed packages need from the ones a transaction replaces.
pub mod requirements;
/// Saving a resolution and making it again elsewhere.
pub mod resolution_case;
/// Module for resolving dependencies.
pub mod resolver;
/// Putting back modes, owners, links and labels of installed files.
pub mod restore;
/// Module for managing services.
pub mod service;
/// Module for creating shims.
pub mod shim;
/// Checking that an install or update fits on the disk.
pub mod space;
/// Packages that were installed in one piece and are split now.
pub mod split;
/// Files an upgrade no longer installs.
pub mod stale_files;
/// What installed packages need and do not have.
pub mod unmet;
/// Utility functions.
pub mod util;
/// Module for integrity verification of packages and archives.
pub mod verify;
/// The older builds registries still keep.
pub mod versions;
