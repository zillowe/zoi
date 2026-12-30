//! PackageKit-compatible D-Bus service.
//!
//! `PackageKit` is the cross-desktop standard for package management over
//! D-Bus. Without it, GNOME Software, KDE Discover, `pkgcli`, `gpk-application`
//! and a long tail of smaller tools simply do not function on a distribution.
//! Implementing it is what makes a `ZoiOS` system usable as a desktop and not
//! only from a terminal.
//!
//! ## Structure, per the upstream specification
//!
//! `PackageKit` is two interfaces, not one:
//!
//! - `org.freedesktop.PackageKit` on the fixed path
//!   `/org/freedesktop/PackageKit`. Properties describing the backend, plus
//!   `CreateTransaction`, which hands out an object path.
//! - `org.freedesktop.PackageKit.Transaction`, on a *fresh object path per
//!   transaction*. Every query and mutation lives here, and **none of those
//!   methods return a value**. Results arrive asynchronously as signals
//!   (`Packages`, `Details`, `RepoDetail`, ...) terminated by `Finished`.
//!
//! Getting that shape wrong is not a cosmetic problem: a client that expects
//! return values from `GetPackages` gets nothing, and one that expects signals
//! from `InstallPackages` waits forever.
//!
//! ## Threading
//!
//! Every transaction method is annotated `org.freedesktop.DBus.GLib.Async` in
//! the specification and must return immediately. Each one therefore does its
//! work on a worker thread and reports back through signals.
//!
//! Results are emitted from those worker threads. What a D-Bus method emits
//! itself (a refused request, a changed property) is written straight to the
//! connection, without taking a lock of the object server, which holds one
//! for the interface while the method runs: that could deadlock.
//!
//! zbus 6 has no blocking connection, so every await point here is driven by
//! `async_io::block_on` on one of those worker threads. The connection itself
//! lives on a dedicated host thread that parks inside an executor for the life
//! of the process - see [`start_packagekit`].
//!
//! ## Authorization
//!
//! The daemon runs as root and any local user can reach it over the system
//! bus. Every mutating method (`InstallPackages`, `InstallFiles`,
//! `RemovePackages`, `UpdatePackages`, `UpgradeSystem`, `RefreshCache`) is
//! therefore checked against polkit for the calling bus name, using upstream
//! `PackageKit`'s action ids, before anything is touched. Root callers are
//! allowed without asking polkit; anything that cannot be positively
//! authorized fails with `NOT_AUTHORIZED`.
//!
//! A transaction belongs to the connection that created it: nobody else may
//! call its methods (root may cancel it), and it does one thing only, as
//! upstream has it.
//!
//! Package ids name packages of the registries. One that Zoi would read as a
//! file or a URL is refused before anything else is done with it (see
//! [`is_registry_source`]): only `InstallFiles`, which asks for the stronger
//! authorization, takes files.
//!
//! ## Package identifiers
//!
//! `PackageKit`'s identifier format is `name;version;arch;origin;data`, e.g.
//! `firefox;141.0;amd64;core;`. It has nothing to do with Zoi's internal ids,
//! so the conversion lives in [`package_id`] and is used everywhere a client
//! can name a package.

// Every method signature in this module is dictated by the PackageKit
// specification rather than chosen here, which puts four pedantic lints in
// direct conflict with the wire contract. They are suppressed for the whole
// module rather than per-item because `#[zbus::interface]` rewrites each impl
// into a generated one, so an attribute placed on the impl does not reach the
// code clippy actually inspects.
//
// - `unused_self`: an interface method is dispatched off `&self` whether or not
//   the body needs the receiver. `VersionMajor` is a constant of the interface,
//   but dropping the receiver would break the generated dispatcher.
// - `used_underscore_binding`: parameters the body ignores are prefixed with an
//   underscore, but the generated dispatcher still names them, so clippy sees
//   them as used. Removing the underscore instead produces 70-odd
//   `unused_variables`, which is strictly worse.
// - `needless_pass_by_value`: D-Bus arguments arrive owned, so borrowing is not
//   available at the boundary.
// - `unnecessary_wraps`: the read-only helpers return `Result<()>` because
//   `start` requires that shape. It is the single funnel every transaction goes
//   through, so a uniform signature is worth more than a locally narrower one.
#![allow(
    clippy::unused_self,
    clippy::used_underscore_binding,
    clippy::needless_pass_by_value,
    clippy::unnecessary_wraps
)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use colored::Colorize;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant};
use zoi::pkg::uninstall::plan::same_package;
use zoi_core::progress::{Cancel, Changed, Code, Event, Line, Phase, State};

// ---------------------------------------------------------------------------
// Enumerations, transcribed from PackageKit's pk-enum.h
//
// The numeric values are part of the wire protocol. Frontends switch on them,
// so they must match upstream exactly and must never be reordered. Each block
// below records the ones Zoi actually emits, with the upstream ordering
// preserved around them.
// ---------------------------------------------------------------------------

/// `PkInfoEnum`, sent as the first field of every `Packages` signal.
///
/// Transcribed in full, including the values Zoi does not currently emit. The
/// numeric positions are the wire protocol and frontends switch on them, so an
/// enum with holes would be unsafe to extend: a future `info::CRITICAL` would
/// silently mean the wrong thing. Values are asserted against upstream in the
/// tests below.
#[allow(dead_code)]
mod info {
    /// Package status is unknown.
    pub(super) const UNKNOWN: u32 = 0;
    /// Package is installed.
    pub(super) const INSTALLED: u32 = 1;
    /// Package is available to be installed.
    pub(super) const AVAILABLE: u32 = 2;
    /// Package update has a low priority.
    pub(super) const LOW: u32 = 3;
    /// Package update is an enhancement.
    pub(super) const ENHANCEMENT: u32 = 4;
    /// Package update has normal priority.
    pub(super) const NORMAL: u32 = 5;
    /// Package update fixes bugs.
    pub(super) const BUGFIX: u32 = 6;
    /// Package update is important.
    pub(super) const IMPORTANT: u32 = 7;
    /// Package update contains a security fix.
    pub(super) const SECURITY: u32 = 8;
    /// Package is blocked. Reported for an update that exists but cannot be
    /// installed, such as a pinned package.
    pub(super) const BLOCKED: u32 = 9;
    /// Package is being downloaded.
    pub(super) const DOWNLOADING: u32 = 10;
    /// Package is updating.
    pub(super) const UPDATING: u32 = 11;
    /// Package is being installed.
    pub(super) const INSTALLING: u32 = 12;
    /// Package is being removed.
    pub(super) const REMOVING: u32 = 13;
    /// Package is running cleanup.
    pub(super) const CLEANUP: u32 = 14;
    /// Package is being obsoleted.
    pub(super) const OBSOLETING: u32 = 15;
    /// Package has finished processing.
    pub(super) const FINISHED: u32 = 18;
    /// Package is being reinstalled.
    pub(super) const REINSTALLING: u32 = 19;
    /// Package is being downgraded.
    pub(super) const DOWNGRADING: u32 = 20;
    /// Package is preparing for installation or removal.
    pub(super) const PREPARING: u32 = 21;
    /// Package is decompressing.
    pub(super) const DECOMPRESSING: u32 = 22;
    /// Package is untrusted.
    pub(super) const UNTRUSTED: u32 = 23;
    /// Package is trusted.
    pub(super) const TRUSTED: u32 = 24;
    /// Package is unavailable.
    pub(super) const UNAVAILABLE: u32 = 25;
    /// Package update severity is critical.
    pub(super) const CRITICAL: u32 = 26;
}

/// `PkStatusEnum`, exposed as the transaction's `Status` property.
///
/// Kept complete for the same reason as [`info`].
#[allow(dead_code)]
mod status {
    /// Unknown status.
    pub(super) const UNKNOWN: u32 = 0;
    /// Waiting.
    pub(super) const WAIT: u32 = 1;
    /// Setting up.
    pub(super) const SETUP: u32 = 2;
    /// Running.
    pub(super) const RUNNING: u32 = 3;
    /// Answering a query.
    pub(super) const QUERY: u32 = 4;
    /// Gathering information.
    pub(super) const INFO: u32 = 5;
    /// Removing packages.
    pub(super) const REMOVE: u32 = 6;
    /// Refreshing the metadata cache.
    pub(super) const REFRESH_CACHE: u32 = 7;
    /// Downloading.
    pub(super) const DOWNLOAD: u32 = 8;
    /// Installing packages.
    pub(super) const INSTALL: u32 = 9;
    /// Updating packages.
    pub(super) const UPDATE: u32 = 10;
    /// Cleaning up.
    pub(super) const CLEANUP: u32 = 11;
    /// Marking packages obsolete.
    pub(super) const OBSOLETE: u32 = 12;
    /// Resolving dependencies.
    pub(super) const DEP_RESOLVE: u32 = 13;
    /// Checking signatures.
    pub(super) const SIG_CHECK: u32 = 14;
    /// Testing the commit.
    pub(super) const TEST_COMMIT: u32 = 15;
    /// Committing.
    pub(super) const COMMIT: u32 = 16;
    /// Awaiting a request.
    pub(super) const REQUEST: u32 = 17;
    /// Finished.
    pub(super) const FINISHED: u32 = 18;
    /// Cancelling.
    pub(super) const CANCEL: u32 = 19;
    /// Waiting for authorization.
    pub(super) const WAITING_FOR_AUTH: u32 = 31;
    /// Copying files.
    pub(super) const COPY_FILES: u32 = 35;
    /// Running a package hook.
    pub(super) const RUN_HOOK: u32 = 36;
}

/// `PkExitEnum`, sent as the first field of `Finished`.
///
/// Kept complete for the same reason as [`info`].
#[allow(dead_code)]
mod exit {
    /// Unknown exit status.
    pub(super) const UNKNOWN: u32 = 0;
    /// The backend exited successfully.
    pub(super) const SUCCESS: u32 = 1;
    /// The backend failed.
    pub(super) const FAILED: u32 = 2;
    /// The backend was cancelled.
    pub(super) const CANCELLED: u32 = 3;
}

/// `PkRoleEnum`, exposed as the transaction's `Role` property.
///
/// Kept complete for the same reason as [`info`].
#[allow(dead_code)]
mod role {
    /// Unknown request.
    pub(super) const UNKNOWN: u32 = 0;
    /// List the packages a package depends on.
    pub(super) const DEPENDS_ON: u32 = 2;
    /// Get package details.
    pub(super) const GET_DETAILS: u32 = 3;
    /// Get the file list of a package.
    pub(super) const GET_FILES: u32 = 4;
    /// Get available packages.
    pub(super) const GET_PACKAGES: u32 = 5;
    /// Get the repository list.
    pub(super) const GET_REPO_LIST: u32 = 6;
    /// List the packages that depend on a package.
    pub(super) const REQUIRED_BY: u32 = 7;
    /// Get update details.
    pub(super) const GET_UPDATE_DETAIL: u32 = 8;
    /// Get available updates.
    pub(super) const GET_UPDATES: u32 = 9;
    /// Install local package files.
    pub(super) const INSTALL_FILES: u32 = 10;
    /// Install packages.
    pub(super) const INSTALL_PACKAGES: u32 = 11;
    /// Install a signing key.
    pub(super) const INSTALL_SIGNATURE: u32 = 12;
    /// Refresh the metadata cache.
    pub(super) const REFRESH_CACHE: u32 = 13;
    /// Remove packages.
    pub(super) const REMOVE_PACKAGES: u32 = 14;
    /// Enable or disable a repository.
    pub(super) const REPO_ENABLE: u32 = 15;
    /// Set a parameter of a repository.
    pub(super) const REPO_SET_DATA: u32 = 16;
    /// Turn package names into package ids.
    pub(super) const RESOLVE: u32 = 17;
    /// Search package details.
    pub(super) const SEARCH_DETAILS: u32 = 18;
    /// Search by file name.
    pub(super) const SEARCH_FILE: u32 = 19;
    /// Search by package group.
    pub(super) const SEARCH_GROUP: u32 = 20;
    /// Search by package name.
    pub(super) const SEARCH_NAME: u32 = 21;
    /// Update packages.
    pub(super) const UPDATE_PACKAGES: u32 = 22;
    /// Find what provides a file or command.
    pub(super) const WHAT_PROVIDES: u32 = 23;
    /// Download packages.
    pub(super) const DOWNLOAD_PACKAGES: u32 = 25;
    /// Get available distribution upgrades.
    pub(super) const GET_DISTRO_UPGRADES: u32 = 26;
    /// Get the package categories.
    pub(super) const GET_CATEGORIES: u32 = 27;
    /// Get the transactions run before.
    pub(super) const GET_OLD_TRANSACTIONS: u32 = 28;
    /// Repair what is installed.
    pub(super) const REPAIR_SYSTEM: u32 = 29;
    /// Get the details of package files.
    pub(super) const GET_DETAILS_LOCAL: u32 = 30;
    /// Get the file lists of package files.
    pub(super) const GET_FILES_LOCAL: u32 = 31;
    /// Remove a repository.
    pub(super) const REPO_REMOVE: u32 = 32;
    /// Upgrade the whole system.
    pub(super) const UPGRADE_SYSTEM: u32 = 33;
}

/// `PkErrorEnum`, sent as the first field of `ErrorCode`.
///
/// Kept complete for the same reason as [`info`].
#[allow(dead_code)]
mod error_code {
    /// Unknown error.
    pub(super) const UNKNOWN: u32 = 0;
    /// Request not supported.
    pub(super) const NOT_SUPPORTED: u32 = 3;
    /// Undefined internal error.
    pub(super) const INTERNAL_ERROR: u32 = 4;
    /// No network access available.
    pub(super) const NO_NETWORK: u32 = 2;
    /// Signature or key verification failure.
    pub(super) const GPG_FAILURE: u32 = 5;
    /// A package could not be downloaded.
    pub(super) const PACKAGE_DOWNLOAD_FAILED: u32 = 10;
    /// Invalid package ID provided.
    pub(super) const PACKAGE_ID_INVALID: u32 = 6;
    /// Requested package is not installed.
    pub(super) const PACKAGE_NOT_INSTALLED: u32 = 7;
    /// Requested package not found.
    pub(super) const PACKAGE_NOT_FOUND: u32 = 8;
    /// Requested package is already installed.
    pub(super) const PACKAGE_ALREADY_INSTALLED: u32 = 9;
    /// Requested group not found.
    pub(super) const GROUP_NOT_FOUND: u32 = 11;
    /// Failed to resolve dependencies.
    pub(super) const DEP_RESOLUTION_FAILED: u32 = 13;
    /// Invalid filter provided.
    pub(super) const FILTER_INVALID: u32 = 14;
    /// An error occurred during the transaction.
    pub(super) const TRANSACTION_ERROR: u32 = 16;
    /// The transaction was cancelled before it changed anything.
    pub(super) const TRANSACTION_CANCELLED: u32 = 17;
    /// The package is part of the system, which needs it.
    pub(super) const CANNOT_REMOVE_SYSTEM_PACKAGE: u32 = 20;
    /// The transaction is past the point where it can be cancelled.
    pub(super) const CANNOT_CANCEL: u32 = 25;
    /// Another program holds the lock.
    pub(super) const CANNOT_GET_LOCK: u32 = 26;
    /// Files of other packages are in the way.
    pub(super) const FILE_CONFLICTS: u32 = 35;
    /// Packages conflict with each other.
    pub(super) const PACKAGE_CONFLICTS: u32 = 36;
    /// No packages to update.
    pub(super) const NO_PACKAGES_TO_UPDATE: u32 = 27;
    /// The package file is invalid.
    pub(super) const INVALID_PACKAGE_FILE: u32 = 38;
    /// `PK_ERROR_ENUM_PACKAGE_INSTALL_BLOCKED`.
    pub(super) const PACKAGE_INSTALL_BLOCKED: u32 = 39;
    /// No space is left on the device.
    pub(super) const NO_SPACE_ON_DEVICE: u32 = 46;
    /// The caller is not authorized to perform the action.
    pub(super) const NOT_AUTHORIZED: u32 = 48;
    /// The package failed to install.
    pub(super) const PACKAGE_FAILED_TO_INSTALL: u32 = 58;
    /// The package failed to be removed.
    pub(super) const PACKAGE_FAILED_TO_REMOVE: u32 = 59;
}

/// `PkRestartEnum`, sent as the first field of `RequireRestart`.
///
/// Ordered by severity, so a client can keep the worst.
#[allow(dead_code)]
mod restart {
    /// Unknown restart state.
    pub(super) const UNKNOWN: u32 = 0;
    /// No restart required.
    pub(super) const NONE: u32 = 1;
    /// The application must be restarted.
    pub(super) const APPLICATION: u32 = 2;
    /// The session must be restarted.
    pub(super) const SESSION: u32 = 3;
    /// The system must be restarted.
    pub(super) const SYSTEM: u32 = 4;
}

/// `PkAuthorizeEnum`, returned by `CanAuthorize`.
///
/// Kept complete for the same reason as [`info`].
#[allow(dead_code)]
mod authorize {
    /// Unknown authorization status.
    pub(super) const UNKNOWN: u32 = 0;
    /// Authorized.
    pub(super) const YES: u32 = 1;
    /// Not authorized.
    pub(super) const NO: u32 = 2;
    /// Interaction is required for authorization.
    pub(super) const INTERACTIVE: u32 = 3;
}

/// `PkFilterEnum`. These are *bit flags*, unlike the other enums.
///
/// Kept complete for the same reason as [`info`].
#[allow(dead_code)]
mod filter {
    /// No filter.
    pub(super) const NONE: u64 = 1 << 1;
    /// Filter for installed packages.
    pub(super) const INSTALLED: u64 = 1 << 2;
    /// Filter for packages that are not installed.
    pub(super) const NOT_INSTALLED: u64 = 1 << 3;
    /// Filter for development packages.
    pub(super) const DEVEL: u64 = 1 << 4;
    /// Filter for non-development packages.
    pub(super) const NOT_DEVEL: u64 = 1 << 5;
    /// Filter for GUI packages.
    pub(super) const GUI: u64 = 1 << 6;
    /// Filter for non-GUI packages.
    pub(super) const NOT_GUI: u64 = 1 << 7;
    /// Filter for free packages.
    pub(super) const FREE: u64 = 1 << 8;
    /// Filter for non-free packages.
    pub(super) const NOT_FREE: u64 = 1 << 9;
    /// Filter for supported packages.
    pub(super) const SUPPORTED: u64 = 1 << 12;
    /// Filter for packages that are not supported.
    pub(super) const NOT_SUPPORTED: u64 = 1 << 13;
    /// Filter for packages that match the basename.
    pub(super) const BASENAME: u64 = 1 << 14;
    /// Filter for packages that do not match the basename.
    pub(super) const NOT_BASENAME: u64 = 1 << 15;
    /// Filter for the newest package of each name.
    pub(super) const NEWEST: u64 = 1 << 16;
    /// Filter out the newest package of each name.
    pub(super) const NOT_NEWEST: u64 = 1 << 17;
    /// Filter for packages matching the architecture.
    pub(super) const ARCH: u64 = 1 << 18;
    /// Filter for packages not matching the architecture.
    pub(super) const NOT_ARCH: u64 = 1 << 19;
    /// Filter for source packages.
    pub(super) const SOURCE: u64 = 1 << 20;
    /// Filter for non-source packages.
    pub(super) const NOT_SOURCE: u64 = 1 << 21;
    /// Filter for application packages.
    pub(super) const APPLICATION: u64 = 1 << 24;
    /// Filter for non-application packages.
    pub(super) const NOT_APPLICATION: u64 = 1 << 25;
    /// Filter for downloaded packages.
    pub(super) const DOWNLOADED: u64 = 1 << 26;
    /// Filter for packages that are not downloaded.
    pub(super) const NOT_DOWNLOADED: u64 = 1 << 27;
}

/// `PkTransactionFlagEnum`, as bits of the `transaction_flags` argument
/// (bit `1 << value`, like the filters).
#[allow(dead_code)]
mod transaction_flag {
    /// Only trusted packages may be installed.
    pub(super) const ONLY_TRUSTED: u64 = 1 << 1;
    /// Work out what would happen, and change nothing.
    pub(super) const SIMULATE: u64 = 1 << 2;
    /// Download the packages only.
    pub(super) const ONLY_DOWNLOAD: u64 = 1 << 3;
    /// Installed packages may be reinstalled.
    pub(super) const ALLOW_REINSTALL: u64 = 1 << 4;
    /// Only reinstall.
    pub(super) const JUST_REINSTALL: u64 = 1 << 5;
    /// Packages may be downgraded.
    pub(super) const ALLOW_DOWNGRADE: u64 = 1 << 6;
}

/// `PkNetworkEnum`, exposed as the root object's `NetworkState` property.
///
/// Kept complete for the same reason as [`info`].
#[allow(dead_code)]
mod network {
    /// Unknown network.
    pub(super) const UNKNOWN: u32 = 0;
    /// Offline, no network.
    pub(super) const OFFLINE: u32 = 1;
    /// Online, network type unknown.
    pub(super) const ONLINE: u32 = 2;
}

/// Bus name `PackageKit` clients expect to talk to.
const BUS_NAME: &str = "org.freedesktop.PackageKit";

/// Object path the root interface is served on.
const ROOT_PATH: &str = "/org/freedesktop/PackageKit";

/// Name of the root interface.
const IFACE_ROOT: &str = "org.freedesktop.PackageKit";

/// Name of the per-transaction interface.
const IFACE_TRANSACTION: &str = "org.freedesktop.PackageKit.Transaction";

/// Major interface version. Clients gate optional features on this.
const VERSION_MAJOR: u32 = 1;

/// Minor interface version.
const VERSION_MINOR: u32 = 2;

/// Micro interface version.
const VERSION_MICRO: u32 = 0;

/// Backend name, shown in frontends in place of a package manager's own.
const BACKEND_NAME: &str = "zoi";

/// Backend description, shown in frontends.
const BACKEND_DESCRIPTION: &str = "Zoi Package Manager";

/// Backend author, shown in frontends.
const BACKEND_AUTHOR: &str = "Zillowe Foundation";

/// Distro id in the `id;version;arch` form the specification requires.
const DISTRO_ID: &str = "zoios;;amd64";

/// How long a transaction that finished, or was never used, is kept before
/// being reclaimed. One that is running is kept however long it takes.
///
/// The specification says the daemon destroys unused transactions after "a few
/// minutes"; this is generous, for clients that read its properties later.
const TRANSACTION_IDLE_TIMEOUT_SECS: u64 = 600;

/// Entries `PackageKit` advertises for its category browser.
///
/// Zoi has no category metadata in `.pkg.lua`, so an honest list beats a
/// fabricated taxonomy that would misfile every package.
const SUPPORTED_GROUPS: u64 = 0;

/// Filters Zoi can actually honour.
///
/// `INSTALLED`/`NOT_INSTALLED`/`BASENAME`/`NEWEST`/`DEVEL` are derived from
/// data Zoi already tracks. The rest are not, and claiming them would make a
/// frontend apply a filter that silently does nothing.
const SUPPORTED_FILTERS: u64 = filter::INSTALLED
    | filter::NOT_INSTALLED
    | filter::BASENAME
    | filter::NOT_BASENAME
    | filter::NEWEST
    | filter::NOT_NEWEST
    | filter::DEVEL
    | filter::NOT_DEVEL;

/// Roles Zoi advertises as available.
const SUPPORTED_ROLES: u64 = (1 << role::GET_PACKAGES)
    | (1 << role::GET_DETAILS)
    | (1 << role::GET_FILES)
    | (1 << role::GET_UPDATES)
    | (1 << role::GET_UPDATE_DETAIL)
    | (1 << role::GET_DISTRO_UPGRADES)
    | (1 << role::GET_REPO_LIST)
    | (1 << role::INSTALL_PACKAGES)
    | (1 << role::REMOVE_PACKAGES)
    | (1 << role::UPDATE_PACKAGES)
    | (1 << role::REFRESH_CACHE)
    | (1 << role::SEARCH_NAME)
    | (1 << role::SEARCH_DETAILS)
    | (1 << role::WHAT_PROVIDES)
    | (1 << role::RESOLVE)
    | (1 << role::DEPENDS_ON)
    | (1 << role::REQUIRED_BY)
    | (1 << role::GET_OLD_TRANSACTIONS);

/// MIME types for local file installs.
const MIME_TYPES: &[&str] = &["application/x-zpa"];

/// polkit's well-known bus name.
const POLKIT_BUS_NAME: &str = "org.freedesktop.PolicyKit1";

/// Object path of polkit's authority.
const POLKIT_AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";

/// Interface of polkit's authority.
const POLKIT_AUTHORITY_IFACE: &str = "org.freedesktop.PolicyKit1.Authority";

/// `CheckAuthorization` flag letting polkit prompt the user for a password.
const POLKIT_ALLOW_USER_INTERACTION: u32 = 1;

/// polkit action ids, shared with upstream `PackageKit` so the policy files
/// (and any administrator overrides of them) a desktop already ships apply.
mod action {
    /// Installing packages from configured repositories.
    pub(super) const PACKAGE_INSTALL: &str =
        "org.freedesktop.packagekit.package-install";
    /// Installing local package files, which bypass repository trust.
    pub(super) const PACKAGE_INSTALL_UNTRUSTED: &str =
        "org.freedesktop.packagekit.package-install-untrusted";
    /// Removing packages.
    pub(super) const PACKAGE_REMOVE: &str =
        "org.freedesktop.packagekit.package-remove";
    /// Updating packages or the whole system.
    pub(super) const SYSTEM_UPDATE: &str =
        "org.freedesktop.packagekit.system-update";
    /// Refreshing repository metadata.
    pub(super) const SYSTEM_SOURCES_REFRESH: &str =
        "org.freedesktop.packagekit.system-sources-refresh";
    /// Triggering (or cancelling) a prepared offline update.
    pub(super) const TRIGGER_OFFLINE_UPDATE: &str =
        "org.freedesktop.packagekit.trigger-offline-update";
    /// Clearing the results of the last offline update.
    pub(super) const CLEAR_OFFLINE_UPDATE: &str =
        "org.freedesktop.packagekit.clear-offline-update";
}

/// Mutable state of one transaction, shared between the D-Bus methods and the
/// worker thread doing the work.
#[derive(Debug)]
struct TransactionState {
    /// `PkRoleEnum` for this transaction. Fixed for its lifetime.
    role: u32,
    /// The user who asked for it, for Zoi's history.
    user: Option<String>,
    /// `PkStatusEnum`, changes as work progresses.
    status: u32,
    /// Completion percentage. 101 means "not calculable", per the spec.
    percentage: u32,
    /// Packages this transaction concerns, as `PackageKit` ids.
    packages: Vec<String>,
    /// Last package touched, surfaced as `LastPackage`.
    last_package: String,
    /// When the transaction was created.
    started: Instant,
    /// Since when nothing has been running: from its creation until it is
    /// given something to do, and again once it finished.
    idle_since: Option<Instant>,
    /// `PkTransactionFlagEnum` bitfield set by the caller, echoed back through
    /// the `TransactionFlags` property.
    transaction_flags: u64,
    /// Hints passed to `SetHints`, e.g. `locale`, `interactive`.
    hints: Vec<String>,
    /// Set when the work failed, reported through `ErrorCode`.
    error: Option<(u32, String)>,
    /// Set once `Finished` has been emitted, so it is emitted exactly once.
    finished: bool,
    /// A cancellation request arrived. Honoured before `zoi` is started, and
    /// passed on to it while it runs.
    cancel_requested: bool,
    /// The transaction changes the system (install, remove, update). Such a
    /// transaction is only reported cancelled when `zoi` did not run, or says
    /// that it stopped.
    mutating: bool,
    /// `zoi` finishes what it is doing now, whatever it is told: the
    /// transaction cannot be cancelled.
    committed: bool,
    /// The process ID of the `zoi` that runs, until it is waited for.
    running: Option<i32>
}

impl TransactionState {
    /// Creates a freshly queued transaction.
    fn new(role: u32) -> Self {
        let now = Instant::now();
        Self {
            role,
            user: None,
            status: status::WAIT,
            percentage: 0,
            packages: Vec::new(),
            last_package: String::new(),
            started: now,
            idle_since: Some(now),
            transaction_flags: 0,
            hints: Vec::new(),
            error: None,
            finished: false,
            cancel_requested: false,
            mutating: false,
            committed: false,
            running: None
        }
    }

    /// Whether a cancellation can still be accepted: the transaction has
    /// not finished, and nothing runs that would not stop.
    fn can_cancel(&self) -> bool {
        !self.finished && !self.committed
    }

    /// Cancels the transaction, stopping the `zoi` that runs. False when it
    /// cannot be cancelled.
    fn cancel(&mut self) -> bool {
        if !self.can_cancel() {
            return false;
        }
        if !self.cancel_requested {
            self.cancel_requested = true;
            self.status = status::CANCEL;
            self.stop_running();
        }
        true
    }

    /// Asks the `zoi` that runs, if any, to stop. Before it changes packages
    /// it ends at once, and after that it undoes what it did.
    fn stop_running(&self) {
        if let Some(pid) = self.running {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGTERM
            );
        }
    }

    /// Takes the transaction for `role`. False when it has a role already:
    /// one transaction does one thing, else the end of the first would be
    /// taken for the end of the second.
    fn claim(&mut self, role: u32) -> bool {
        if self.role != role::UNKNOWN || self.finished {
            return false;
        }
        self.role = role;
        self.status = status::WAIT;
        self.idle_since = None;
        true
    }

    /// Marks the transaction finished. False when it was already.
    fn finish(&mut self) -> bool {
        if self.finished {
            return false;
        }
        self.finished = true;
        self.status = status::FINISHED;
        self.idle_since = Some(Instant::now());
        true
    }

    /// Whether the transaction has been idle too long at `now` to be kept.
    fn is_expired(&self, now: Instant) -> bool {
        self.idle_since.is_some_and(|since| {
            now.saturating_duration_since(since).as_secs()
                > TRANSACTION_IDLE_TIMEOUT_SECS
        })
    }

    /// What clients follow while the transaction runs.
    fn visible(&self) -> VisibleState {
        VisibleState {
            role: self.role,
            status: self.status,
            percentage: self.percentage,
            last_package: self.last_package.clone(),
            allow_cancel: self.can_cancel()
        }
    }
}

/// The properties of a transaction that change while it runs. Clients learn
/// of a change from `PropertiesChanged`; they do not poll.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VisibleState {
    /// The `Role` property.
    role: u32,
    /// The `Status` property.
    status: u32,
    /// The `Percentage` property.
    percentage: u32,
    /// The `LastPackage` property.
    last_package: String,
    /// The `AllowCancel` property.
    allow_cancel: bool
}

/// The properties that differ between `before` and `after`, with their new
/// values.
fn changed_properties(
    before: &VisibleState,
    after: &VisibleState
) -> HashMap<&'static str, OwnedVariant> {
    let mut changed = HashMap::new();
    if before.role != after.role {
        changed.insert("Role", OwnedVariant::from(after.role));
    }
    if before.status != after.status {
        changed.insert("Status", OwnedVariant::from(after.status));
    }
    if before.percentage != after.percentage {
        changed.insert("Percentage", OwnedVariant::from(after.percentage));
    }
    if before.last_package != after.last_package {
        changed.insert("LastPackage", owned_str(&after.last_package));
    }
    if before.allow_cancel != after.allow_cancel {
        changed.insert("AllowCancel", OwnedVariant::from(after.allow_cancel));
    }
    changed
}

/// The error a transaction cancelled before it changed anything fails with.
fn cancelled() -> anyhow::Error {
    PkError {
        code: error_code::TRANSACTION_CANCELLED,
        message: "The transaction was cancelled before it changed anything."
            .to_string()
    }
    .into()
}

/// Handle used by worker threads to report progress back to a client.
#[derive(Clone)]
struct Reporter {
    /// Object path signals are emitted from.
    path: Arc<str>,
    /// Shared transaction state.
    state: Arc<Mutex<TransactionState>>,
    /// The names of the signals sent, for the tests, which have no bus.
    #[cfg(test)]
    sent: Arc<Mutex<Vec<String>>>
}

impl Reporter {
    /// Builds a reporter for a transaction object.
    fn new(path: &str, state: Arc<Mutex<TransactionState>>) -> Self {
        Self {
            path: Arc::from(path),
            state,
            #[cfg(test)]
            sent: Arc::default()
        }
    }

    /// Changes the state with `apply` and tells the client which properties
    /// that changed, after the state's lock is released. `None` when the
    /// state cannot be locked.
    fn change<T>(
        &self,
        apply: impl FnOnce(&mut TransactionState) -> T
    ) -> Option<T> {
        let (outcome, changed) = {
            let mut state = self.state.lock().ok()?;
            let before = state.visible();
            let outcome = apply(&mut state);
            (outcome, changed_properties(&before, &state.visible()))
        };
        if !changed.is_empty() {
            let _ = self.emit(
                properties_interface(),
                "PropertiesChanged",
                &(IFACE_TRANSACTION, changed, Vec::<&str>::new())
            );
        }
        Some(outcome)
    }

    /// Emits the root object's `signal` (one without arguments), which tells
    /// every client that what it shows may be out of date.
    fn announce(&self, signal: &str) {
        #[cfg(test)]
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(signal.to_string());
        }
        let Ok(conn) = dbus_connection() else {
            return;
        };
        let Ok(emitter) = SignalEmitter::new(&conn, ROOT_PATH) else {
            return;
        };
        let _ = async_io::block_on(emitter.emit::<_, _, _>(
            root_interface(),
            signal,
            &()
        ));
    }

    /// Emits a signal on the transaction interface.
    ///
    /// Transport failures are swallowed. A client that disconnected mid
    /// transaction is normal and must not turn into an error on the worker's
    /// side; the work still has to finish and be committed.
    fn emit<B>(
        &self,
        interface: zbus::names::InterfaceName<'static>,
        signal: &str,
        body: &B
    ) -> Result<()>
    where
        B: serde::ser::Serialize + zbus::zvariant::DynamicType
    {
        #[cfg(test)]
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(signal.to_string());
        }
        let conn = dbus_connection()?;
        let emitter = SignalEmitter::new(&conn, self.path.as_ref())
            .with_context(|| {
                format!("Failed to build a signal emitter for {}", self.path)
            })?;

        // Emission is async in zbus, but it only writes to the connection: it
        // waits for no lock of the object server.
        let result = async_io::block_on(
            emitter.emit::<_, _, _>(interface, signal, body)
        );
        let _ = result;
        Ok(())
    }

    /// Tells that the package `id` is in the state `info`, and that `status`
    /// is what happens to it.
    fn package_is(&self, id: &str, info: u32, status: u32) {
        let _ = self.change(|state| {
            state.last_package = id.to_string();
            if !state.packages.iter().any(|p| p == id) {
                state.packages.push(id.to_string());
            }
        });
        self.packages(vec![(info, id.to_string(), String::new())]);
        let percentage = if info == info::FINISHED { 100 } else { 0 };
        self.item_progress(id, status, percentage);
    }

    /// Emits a `Packages` signal.
    fn packages(&self, packages: Vec<(u32, String, String)>) {
        let _ = self.emit(transaction_interface(), "Packages", &(packages,));
    }

    /// Emits `ItemProgress` for one package.
    fn item_progress(&self, id: &str, status: u32, percentage: u32) {
        let _ = self.emit(
            transaction_interface(),
            "ItemProgress",
            &(id, status, percentage)
        );
    }

    /// Emits `RequireRestart`.
    fn require_restart(&self, restart_type: u32, package_id: &str) {
        let _ = self.emit(
            transaction_interface(),
            "RequireRestart",
            &(restart_type, package_id)
        );
    }

    /// Updates the in-memory status and mirrors it to the client.
    fn set_status(&self, new_status: u32) {
        let _ = self.change(|state| state.status = new_status);
    }

    /// Advances progress without ever reporting a false completion.
    ///
    /// Capped below 100 while work continues, because a client that sees 100%
    /// may hide its progress UI and then show nothing while the transaction is
    /// still running.
    fn set_percentage(&self, percentage: u32) {
        let _ = self.change(|state| state.percentage = percentage.min(99));
    }

    /// Records a package as touched and reports it. Only by a full id: the
    /// client libraries reject anything else (a bare name a client sent, a
    /// file).
    fn touch(&self, package_id: &str, info: u32) {
        let package_id = package_id.trim();
        if package_id.split(';').count() != 4 {
            return;
        }
        let _ = self.change(|state| {
            state.last_package = package_id.to_string();
            if !state.packages.iter().any(|p| p == package_id) {
                state.packages.push(package_id.to_string());
            }
        });
        self.packages(vec![(info, package_id.to_string(), String::new())]);
        self.item_progress(package_id, status::RUNNING, 0);
    }

    /// Emits `ErrorCode` and `Finished(failed)`.
    fn fail(&self, code: u32, details: String) {
        let first = self.change(|state| {
            if !state.finish() {
                return false;
            }
            state.percentage = 100;
            state.error = Some((code, details.clone()));
            true
        });
        if first != Some(true) {
            return;
        }

        let _ =
            self.emit(transaction_interface(), "ErrorCode", &(code, details));
        let runtime = self.elapsed_ms();
        let _ = self.emit(
            transaction_interface(),
            "Finished",
            &(exit::FAILED, runtime)
        );
    }

    /// Emits `Finished(success)` exactly once.
    fn succeed(&self) {
        let first = self.change(|state| {
            if !state.finish() {
                return false;
            }
            state.percentage = 100;
            true
        });
        if first != Some(true) {
            return;
        }

        let runtime = self.elapsed_ms();
        let _ = self.emit(
            transaction_interface(),
            "Finished",
            &(exit::SUCCESS, runtime)
        );
    }

    /// Returns milliseconds elapsed so far.
    fn elapsed_ms(&self) -> u32 {
        let Ok(state) = self.state.lock() else {
            return 0;
        };
        u32::try_from(state.started.elapsed().as_millis()).unwrap_or(u32::MAX)
    }

    /// Returns true once a cancellation has been requested.
    fn cancel_requested(&self) -> bool {
        self.state.lock().is_ok_and(|s| s.cancel_requested)
    }
}

/// The root interface name, for signal emission.
///
/// `SignalEmitter::emit` takes the interface name as a value, not as a type, so
/// it has to be constructed at each call site. A helper keeps that in one
/// place.
fn root_interface() -> zbus::names::InterfaceName<'static> {
    IFACE_ROOT
        .try_into()
        .expect("the root interface name is a valid D-Bus name")
}

/// The transaction interface name, for signal emission.
fn transaction_interface() -> zbus::names::InterfaceName<'static> {
    IFACE_TRANSACTION
        .try_into()
        .expect("the transaction interface name is a valid D-Bus name")
}

/// The standard properties interface, whose `PropertiesChanged` tells clients
/// about a transaction's progress.
fn properties_interface() -> zbus::names::InterfaceName<'static> {
    "org.freedesktop.DBus.Properties"
        .try_into()
        .expect("the properties interface name is a valid D-Bus name")
}

/// Converts a string into an `OwnedVariant` for a `a{sv}` dictionary.
///
/// `zvariant` only implements `From<&str>` for the borrowed `Value`, so the
/// conversion goes through `Str`. Wrapped in a helper because every `Details`
/// key needs it and getting it wrong is a type error at each site.
fn owned_str(value: &str) -> OwnedVariant {
    OwnedVariant::from(zbus::Str::from(value))
}

/// One record of the `UpdateDetails` signal: `(sasasasasasussuss)`, fixed by
/// the `PackageKit` specification. In order: the package id, the ids it
/// updates, the ids it makes obsolete, the URLs of its vendor, of bug reports
/// and of vulnerabilities, the restart it needs, what it changes, its
/// changelog, its stability, and when it was issued and updated.
type UpdateDetail = (
    String,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    u32,
    String,
    String,
    u32,
    String,
    String
);

/// The `PackageKit` name of a Zoi package: its name, or `name:sub` for a
/// sub-package (Zoi's own spelling, as in `zoi install gcc:libgcc`).
///
/// The `AppStream` catalog a registry publishes names packages the same way
/// (`<pkgname>`): GNOME Software and Discover resolve a component's
/// `pkgname` and match the ids this backend returns by their name, so the
/// two must agree exactly for an app to show as installable or installed.
fn pk_name(name: &str, sub: Option<&str>) -> String {
    match sub {
        Some(sub) if !sub.is_empty() => format!("{name}:{sub}"),
        _ => name.to_string()
    }
}

/// The `data` of the id of an installed package from `repo`, as `PackageKit`
/// backends write it (`installed:<repo>`): frontends show the repository
/// after the prefix as the package's origin.
fn installed_data(repo: &str) -> String {
    format!("installed:{repo}")
}

/// Builds a `PackageKit` package id.
///
/// Format is fixed by `PackageKit` 1.x, which the frontends on the system
/// link against: `name;version;arch;data`, exactly four fields
/// (`pk_package_id_split` rejects any other count, so a frontend drops the
/// whole package). `data` is the repository an available package comes
/// from, or [`installed_data`] for an installed one. `arch` is `noarch`
/// because a Zoi package definition does not carry a per-package
/// architecture; the binary it installs does.
fn package_id(
    name: &str,
    sub: Option<&str>,
    version: &str,
    data: &str
) -> String {
    format!("{};{version};noarch;{data}", pk_name(name, sub))
}

/// The id of an installed package.
fn installed_id(manifest: &zoi_core::types::InstallManifest) -> String {
    package_id(
        &manifest.name,
        manifest.sub_package.as_deref(),
        &manifest.version,
        &installed_data(&manifest.repo)
    )
}

/// The id of a registry package (or sub-package, see
/// [`available_packages`]) at `version`.
fn available_id(pkg: &zoi_core::types::Package, version: &str) -> String {
    package_id(
        &pkg.name,
        pkg.sub_package.as_deref(),
        version,
        &repository_data(pkg.registry_handle.as_deref(), &pkg.repo)
    )
}

/// The `data` of the id of an available package: its repository, and for one
/// of an added registry (`added`) that registry too, as in a Zoi source
/// (`#handle@repo`), or the id would name a package of the default registry.
fn repository_data(added: Option<&str>, repo: &str) -> String {
    added.map_or_else(|| repo.to_string(), |handle| format!("#{handle}@{repo}"))
}

/// The handle of the default registry, when there is one.
fn default_registry_handle() -> Option<String> {
    zoi_core::config::read_config()
        .ok()?
        .default_registry
        .map(|r| r.handle)
        .filter(|h| !h.is_empty())
}

/// `handle` when it names a registry other than the `default` one.
fn added_registry<'a>(
    handle: &'a str,
    default: Option<&str>
) -> Option<&'a str> {
    (!handle.is_empty() && default != Some(handle)).then_some(handle)
}

/// Whether `repo` (`main`, or a nested `main/gnome`) is one of the
/// `active` repositories or inside one.
fn repo_is_active(repo: &str, active: &[String]) -> bool {
    active.iter().any(|a| {
        repo == a
            || repo
                .strip_prefix(a.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Whether the registry `handle` was synced. Opening the index of one that
/// was not would create it.
fn has_index(handle: &str) -> bool {
    !handle.is_empty()
        && zoi_db::get_db_path(handle).is_ok_and(|path| path.is_file())
}

/// The packages the registries offer, as the last sync indexed them: one
/// entry per package, and one per sub-package of a split package (with
/// `sub_package` set). First those of the default registry in its active
/// repositories, then every one of the added registries, which are the only
/// ones with a `registry_handle`.
///
/// Read from the registry's index rather than by evaluating every recipe,
/// so a frontend resolving hundreds of catalog components at start-up is
/// answered quickly, and with the repository as the registry names it
/// (`main/gnome`), which is what a source like `@main/gnome/name` needs.
fn available_packages() -> Vec<zoi_core::types::Package> {
    let Ok(config) = zoi_core::config::read_config() else {
        return Vec::new();
    };
    let offered = |handle: &str| {
        if has_index(handle) {
            zoi_db::list_all_packages(handle).unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    let mut packages = Vec::new();
    if let Some(registry) = &config.default_registry {
        packages.extend(
            offered(&registry.handle)
                .into_iter()
                .filter(|p| repo_is_active(&p.repo, &config.repos))
                .map(|mut p| {
                    p.registry_handle = None;
                    p
                })
        );
    }
    for registry in &config.added_registries {
        packages.extend(offered(&registry.handle).into_iter().map(|mut p| {
            p.registry_handle = Some(registry.handle.clone());
            p
        }));
    }
    packages
}

/// Returns a registry package's version, falling back when it is unresolved.
///
/// `types::Package::version` is `Option` because a definition can declare only
/// `versions` (a channel map) and have the resolver fill it in later. A package
/// still carrying `None` here has not been resolved, and emitting an id with an
/// empty version would produce something no client could act on.
fn package_version(pkg: &zoi_core::types::Package) -> Option<&str> {
    pkg.version.as_deref().filter(|v| !v.is_empty())
}

/// A package named by a client: a `PackageKit` id
/// (`name;version;arch;data`, or the five-field
/// `name;version;arch;origin;data` of `PackageKit` 2) or a bare name, with
/// the parts it gave. The name may be `name:sub` for a sub-package (see
/// [`pk_name`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PkId {
    /// Package name, without the sub-package.
    name: String,
    /// Sub-package, when the name has one (`gcc:libgcc`).
    sub: Option<String>,
    /// Version, when the id has one.
    version: Option<String>,
    /// Repository (`core`, `main`, ...), when the id has one.
    repo: Option<String>,
    /// The handle of the added registry the repository is in, when the id
    /// names one (see [`repository_data`]).
    registry: Option<String>
}

impl PkId {
    /// Parses what a client sent. A Zoi source (`@core/name`,
    /// `#handle@core/name`) is kept whole as the name.
    fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.starts_with('@') {
            return Self {
                name: trimmed.to_string(),
                sub: None,
                version: None,
                repo: None,
                registry: None
            };
        }
        let mut parts = trimmed.split(';');
        let full_name = parts.next().unwrap_or(trimmed).trim();
        let part = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(String::from)
        };
        let version = part(parts.next());
        let _arch = parts.next();
        // The fourth field is `data` in a PackageKit 1 id and `origin` in a
        // PackageKit 2 one: either way the repository, written
        // `installed:<repo>` for an installed package. Bare `installed` and
        // `local` name no repository.
        let repo = part(parts.next())
            .map(|r| {
                if let Some(repo) = r.strip_prefix("installed:") {
                    repo.to_string()
                } else {
                    r
                }
            })
            .filter(|r| {
                !r.is_empty() && !matches!(r.as_str(), "installed" | "local")
            });
        let (registry, repo) = match repo
            .as_deref()
            .and_then(|r| r.strip_prefix('#'))
            .and_then(|r| r.split_once('@'))
        {
            Some((registry, inside)) => {
                (Some(registry.to_string()), Some(inside.to_string()))
            }
            None => (None, repo)
        };
        // `name:sub`, unless the name is a Zoi source, whose own syntax
        // the resolver reads.
        let is_source = full_name.contains(['@', '/', '#']);
        let (name, sub) = match full_name.rsplit_once(':') {
            Some((name, sub))
                if !is_source && !name.is_empty() && !sub.is_empty() =>
            {
                (name.to_string(), Some(sub.to_string()))
            }
            _ => (full_name.to_string(), None)
        };
        Self {
            name,
            sub,
            version,
            repo,
            registry
        }
    }

    /// The Zoi source installing (or removing) exactly this package:
    /// `#handle@repo/name:sub@version` with the parts the id has.
    fn source(&self) -> String {
        let name = pk_name(&self.name, self.sub.as_deref());
        let mut source = match &self.repo {
            Some(repo) if !self.name.starts_with('@') => {
                let registry = self
                    .registry
                    .as_ref()
                    .map(|handle| format!("#{handle}"))
                    .unwrap_or_default();
                format!("{registry}@{repo}/{name}")
            }
            _ => name
        };
        if let Some(version) = &self.version {
            source.push('@');
            source.push_str(version);
        }
        source
    }

    /// Whether an installed package is the one this id names. A name
    /// without a sub-package matches every installed sub-package of it.
    fn matches(&self, manifest: &zoi_core::types::InstallManifest) -> bool {
        manifest.name == self.name
            && self
                .sub
                .as_ref()
                .is_none_or(|s| manifest.sub_package.as_ref() == Some(s))
            && self.version.as_ref().is_none_or(|v| *v == manifest.version)
            && self.repo.as_ref().is_none_or(|r| *r == manifest.repo)
            && self
                .registry
                .as_ref()
                .is_none_or(|r| *r == manifest.registry_handle)
    }

    /// Whether a registry package (or sub-package, see
    /// [`available_packages`]) is the one this id names.
    fn matches_available(&self, pkg: &zoi_core::types::Package) -> bool {
        pkg.name == self.name
            && pkg.sub_package == self.sub
            && self.repo.as_ref().is_none_or(|r| *r == pkg.repo)
            && (self.registry.is_none() || self.registry == pkg.registry_handle)
            && self
                .version
                .as_ref()
                .is_none_or(|v| package_version(pkg) == Some(v.as_str()))
    }

    /// Whether `manifest` is installed at the version of `pkg` (the same
    /// package and sub-package), so `pkg` is not "available".
    fn installed_as(
        manifest: &zoi_core::types::InstallManifest,
        pkg: &zoi_core::types::Package,
        version: &str
    ) -> bool {
        manifest.name == pkg.name
            && manifest.sub_package == pkg.sub_package
            && manifest.version == version
    }
}

/// The Zoi sources that install the packages of `ids`: the versions they
/// name, but for a newest one that the synced index does not have the archive
/// of. The ids have it from the daemon, not from the user, so Zoi may install
/// the last published build instead, as it does for a plain name.
fn install_sources(ids: &[String]) -> Vec<String> {
    let mut published = zoi_db::LastPublished::default();
    let default = default_registry_handle();
    ids.iter()
        .map(|id| {
            let mut id = PkId::parse(id);
            let registry = id.registry.as_ref().or(default.as_ref());
            let is_waiting = registry.zip(id.repo.as_ref()).is_some_and(
                |(registry, repo)| {
                    let sub = id.sub.as_deref();
                    published
                        .instead_of_newest(registry, repo, &id.name, sub)
                        .is_some()
                        && zoi_db::get_indexed_full_version(
                            registry, &id.name, sub, repo
                        )
                        .is_ok_and(|newest| {
                            newest.is_some_and(|newest| {
                                let newest =
                                    zoi_core::version::FullVersion::parse(
                                        &newest
                                    );
                                id.version.as_deref() == Some(newest.version)
                            })
                        })
                }
            );
            if is_waiting {
                id.version = None;
            }
            id.source()
        })
        .collect()
}

/// The Zoi sources that update the packages of `ids`, whatever version the
/// ids name.
fn update_sources(ids: &[String]) -> Vec<String> {
    ids.iter()
        .map(|id| {
            PkId {
                version: None,
                ..PkId::parse(id)
            }
            .source()
        })
        .collect()
}

/// Whether `source` can only name a package of a registry:
/// `#handle@repo/name:sub@version`, with the parts it has.
///
/// `zoi` also takes recipes, archives and Git repositories by path and URL.
/// Those are for `InstallFiles`: evaluating what the caller wrote is more
/// than installing or updating a registry's package, and simulating asks for
/// no authorization at all.
fn is_registry_source(source: &str) -> bool {
    /// A name as registries, repositories and packages have them.
    fn plain(part: &str) -> bool {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .chars()
                .all(|c| c.is_alphanumeric() || "._+-".contains(c))
    }
    /// Whether `zoi` takes what ends like this for a file.
    fn is_file(part: &str) -> bool {
        let part = part.to_lowercase();
        [
            ".pkg.lua",
            ".manifest.yaml",
            ".manifest.json",
            ".zpa",
            ".zsa"
        ]
        .iter()
        .any(|extension| part.ends_with(extension))
    }

    let (handle, in_repo, rest) = if let Some(rest) = source.strip_prefix('#') {
        let Some((handle, rest)) = rest.split_once('@') else {
            return false;
        };
        (Some(handle), true, rest)
    } else if let Some(rest) = source.strip_prefix('@') {
        (None, true, rest)
    } else {
        (None, false, source)
    };
    let (path, version) = match rest.split_once('@') {
        Some((path, version)) => (path, Some(version)),
        None => (rest, None)
    };
    let (repo, name) = match path.rsplit_once('/') {
        Some((repo, name)) => (Some(repo), name),
        None => (None, path)
    };
    let (name, sub) = match name.split_once(':') {
        Some((name, sub)) => (name, Some(sub)),
        None => (name, None)
    };
    handle.is_none_or(plain)
        && repo.is_some() == in_repo
        && repo.is_none_or(|repo| repo.split('/').all(plain))
        && plain(name)
        && sub.is_none_or(plain)
        && version
            .is_none_or(|v| !v.is_empty() && !v.contains(['/', '\\', '\0']))
        && !source.split(['@', ':', '/']).any(is_file)
}

/// Whether `filter` lets through a package that is (`installed`) or is not
/// installed. Filters other than `installed`/`~installed` do not exclude
/// anything here.
fn filter_allows(filter: u64, installed: bool) -> bool {
    if filter_wants_installed(filter) && !installed {
        return false;
    }
    !(filter_wants_available(filter) && installed)
}

/// The advisories that affect the installed build `manifest` and not the build
/// `new`: what the update to that fixes.
fn advisories_fixed(
    manifest: &zoi_core::types::InstallManifest,
    new: zoi_core::version::FullVersion<'_>
) -> Vec<zoi_core::types::Advisory> {
    let mut advisories = zoi_db::get_advisories_for_package_in_repo(
        &manifest.registry_handle,
        Some(&manifest.repo),
        &manifest.name,
        manifest.sub_package.as_deref()
    )
    .unwrap_or_default();
    advisories.retain(|advisory| is_fixed(advisory, manifest, new));
    advisories
}

/// Whether `advisory` affects the build `manifest` and not the build `new`.
fn is_fixed(
    advisory: &zoi_core::types::Advisory,
    manifest: &zoi_core::types::InstallManifest,
    new: zoi_core::version::FullVersion<'_>
) -> bool {
    let affects = |build| {
        zoi_core::version::version_in_range(&advisory.affected_range, build)
    };
    let installed = zoi_core::version::FullVersion::new(
        manifest.epoch,
        &manifest.version,
        &manifest.revision
    );
    affects(installed) == Some(true) && affects(new) == Some(false)
}

/// How an update that fixes `advisories` is announced: any known security
/// problem makes it a security update, as desktops show only those as such,
/// and a critical one a critical update. `None` when there are none.
fn update_info_from_advisories(
    advisories: &[zoi_core::types::Advisory]
) -> Option<u32> {
    use zoi_core::types::Severity;

    let worst = advisories.iter().map(|advisory| advisory.severity).max()?;
    Some(if worst == Severity::Critical {
        info::CRITICAL
    } else {
        info::SECURITY
    })
}

/// Renders an installed manifest as a `Packages` tuple.
///
/// The tuple is `(info, package_id, summary)`, matching the `a(uss)` signature.
fn installed_entry(
    manifest: &zoi_core::types::InstallManifest
) -> (u32, String, String) {
    (
        info::INSTALLED,
        installed_id(manifest),
        manifest.description.clone()
    )
}

/// Returns true when a filter bitfield asks for installed packages only.
fn filter_wants_installed(filter: u64) -> bool {
    filter & filter::INSTALLED != 0
}

/// Returns true when a filter bitfield asks for uninstalled packages only.
fn filter_wants_available(filter: u64) -> bool {
    filter & filter::NOT_INSTALLED != 0
}

/// Reports whether the host currently has usable network connectivity.
///
/// Deliberately conservative: `/sys/class/net` is consulted for a non-loopback
/// interface that is up, and anything ambiguous is reported as offline so a
/// frontend offers offline mode rather than failing a download.
fn network_state() -> u32 {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return network::UNKNOWN;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "lo" {
            continue;
        }
        if let Ok(operstate) =
            std::fs::read_to_string(entry.path().join("operstate"))
            && (operstate.trim() == "up" || operstate.trim() == "unknown")
        {
            return network::ONLINE;
        }
    }

    network::OFFLINE
}

/// Builds the argument vector for a `zoi` invocation.
///
/// `PackageKit` work always targets system scope: the daemon runs as root, and
/// a desktop package manager that quietly installed into a user's home
/// directory would be actively harmful. Every subcommand used here (`install`,
/// `uninstall`, `update`, `sync`) accepts `--scope`.
///
/// Positional arguments come from D-Bus clients, so they are placed after
/// `--`: even if validation were bypassed, a value such as `--repo=...` could
/// then never be parsed as an option.
fn zoi_argv(
    subcommand: &str,
    flags: &[&str],
    positionals: &[String]
) -> Vec<String> {
    let mut argv = vec![
        subcommand.to_string(),
        "--yes".to_string(),
        "--scope".to_string(),
        "system".to_string(),
    ];
    argv.extend(flags.iter().map(|f| (*f).to_string()));
    if !positionals.is_empty() {
        argv.push("--".to_string());
        argv.extend(positionals.iter().cloned());
    }
    argv
}

/// Rejects client-supplied package names that `zoi` could misread.
///
/// Empty names and names starting with `-` (which would otherwise be parsed as
/// options) are refused with `PACKAGE_ID_INVALID`.
fn validate_package_names(names: &[String]) -> Result<()> {
    if let Some(bad) = names
        .iter()
        .find(|n| n.is_empty() || n.starts_with('-') || n.contains('\0'))
    {
        return Err(PkError {
            code: error_code::PACKAGE_ID_INVALID,
            message: format!("Invalid package id '{bad}'")
        }
        .into());
    }
    Ok(())
}

/// Rejects client-supplied file paths that are not absolute.
///
/// `InstallFiles` takes full paths by specification. Requiring an absolute
/// path also rules out anything `zoi` could read as an option or as a
/// registry package name.
fn validate_file_paths(paths: &[String]) -> Result<()> {
    if let Some(bad) = paths.iter().find(|p| {
        p.contains('\0') || !std::path::Path::new(p.as_str()).is_absolute()
    }) {
        return Err(PkError {
            code: error_code::INVALID_PACKAGE_FILE,
            message: format!("'{bad}' is not an absolute file path")
        }
        .into());
    }
    Ok(())
}

/// Whether `zoi <argv>` installs, updates or removes packages, rather than
/// only fetching something.
fn changes_packages(argv: &[String]) -> bool {
    argv.first().is_some_and(|command| {
        matches!(command.as_str(), "install" | "uninstall" | "update")
    }) && !argv.iter().any(|arg| arg == "--download-only")
}

/// Asks logind not to shut down or suspend the machine until what this
/// returns is dropped: a package transaction cut short can leave a system
/// that does not boot. `None` when logind does not answer, which does not
/// keep the change from being made.
fn hold_off_shutdown() -> Option<zbus::OwnedFd> {
    let conn = dbus_connection().ok()?;
    let held = async_io::block_on(async {
        let reply = conn
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "Inhibit",
                &(
                    "shutdown:sleep:idle",
                    "Zoi",
                    "Software is being installed or removed",
                    "block"
                )
            )
            .await?;
        let body = reply.body();
        let held: zbus::OwnedFd = body.deserialize()?;
        Ok::<_, zbus::Error>(held)
    });
    held.inspect_err(|e| {
        eprintln!(
            "Warning: cannot hold off a shutdown while packages change: {e}"
        );
    })
    .ok()
}

/// Runs `zoi` with a prepared argument vector, following what it tells about
/// itself (`--progress-fd`) and mapping failure to an error. While it changes
/// packages, the machine is kept from shutting down (see
/// [`hold_off_shutdown`]). `Cancel` reaches it while it runs, as long as it
/// can be stopped without leaving something half done.
///
/// Both pipes are drained while the child runs. Reading only one would let the
/// other fill its pipe buffer and block the child forever, which with a chatty
/// `zoi update` is a matter of when, not if.
fn run_zoi(argv: &[String], reporter: &Reporter) -> Result<()> {
    run_zoi_with(argv, None, reporter)
}

/// [`run_zoi`] with the registries in the directory `registries` instead of
/// the synced ones, if one is given.
fn run_zoi_with(
    argv: &[String],
    registries: Option<&std::path::Path>,
    reporter: &Reporter
) -> Result<()> {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::{Command, Stdio};

    let goes_on = reporter
        .change(|state| {
            if state.cancel_requested {
                return false;
            }
            state.mutating = true;
            state.percentage = PERCENTAGE_UNKNOWN;
            true
        })
        .context("transaction state is poisoned")?;
    if !goes_on {
        return Err(cancelled());
    }
    let _awake = changes_packages(argv).then(hold_off_shutdown).flatten();

    let mut cmd = Command::new("zoi");
    // Its messages go to standard error then, the progress to the pipe.
    cmd.args(["--progress-fd", "1"]).args(argv);
    if let Some(user) = reporter.change(|state| state.user.clone()).flatten() {
        cmd.env(zoi_core::invocation::ON_BEHALF_OF, user);
    }
    if let Some(registries) = registries {
        cmd.env("ZOI_DB_DIR", registries);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let (mut child, _program) = crate::ending::Program::start(&mut cmd)
        .with_context(|| format!("Failed to run 'zoi {}'", argv.join(" ")))?;
    let _ = reporter.change(|state| {
        state.running = i32::try_from(child.id()).ok();
        if state.cancel_requested {
            // Asked while it was being started.
            state.stop_running();
        }
    });

    // stderr is drained on its own thread so stdout can be read here.
    let messages = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            let mut captured = String::new();
            for line in zoi_core::process::output_lines(stderr) {
                eprintln!("{}", line.dimmed());
                captured.push_str(&line);
                captured.push('\n');
            }
            captured
        })
    });
    let doing = argv.first().map_or("", String::as_str);
    let outcome = child
        .stdout
        .take()
        .and_then(|stdout| follow(stdout, doing, reporter));
    // Its process ID is another program's once it was waited for.
    let _ = reporter.change(|state| {
        state.running = None;
        state.committed = true;
    });
    let status = child.wait().context("Failed to wait for 'zoi'")?;
    // What this process remembers of the store and the registries is from
    // before.
    zoi_core::utils::invalidate_run_caches();
    let captured = messages
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    if status.success() {
        return Ok(());
    }
    let terminated = nix::sys::signal::Signal::SIGTERM as i32;
    if outcome.is_none() && status.signal() == Some(terminated) {
        // It only lets itself be ended like this before it changes anything.
        return Err(cancelled());
    }
    if changes_packages(argv)
        && outcome.as_ref().is_none_or(|o| o.changed != Changed::No)
    {
        invalidate_offline_update();
        announce_changed_packages(reporter);
    }
    let (code, message) =
        outcome.map_or((Code::Failed, None), |o| (o.code, o.message));
    // What `zoi` has no code for may still be told by its text.
    let code =
        failure_code(code).unwrap_or_else(|| classify_failure(&captured));
    let message = message.unwrap_or_else(|| captured.trim().to_string());
    Err(PkError { code, message }.into())
}

/// The percentage that says that it is not known, as the specification has
/// it.
const PERCENTAGE_UNKNOWN: u32 = 101;

/// How `zoi` says it ended.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    /// Whether packages changed.
    changed: Changed,
    /// Why it failed.
    code: Code,
    /// The same, for people.
    message: Option<String>
}

/// Tells the client what the running `zoi <doing>` writes to `output`, line by
/// line, until it ends. Returns how it says it ended; `None` when it does
/// not, as it was ended.
fn follow(
    output: impl std::io::Read,
    doing: &str,
    reporter: &Reporter
) -> Option<Outcome> {
    let default_registry = default_registry_handle();
    let mut outcome = None;
    for line in zoi_core::process::output_lines(output) {
        let Some(line) = Line::parse(&line) else {
            continue;
        };
        if let Some(percent) = line.percent {
            reporter.set_percentage(u32::from(percent));
        }
        match line.event {
            // It goes on as another process.
            Event::Start { .. } => outcome = None,
            Event::Phase { phase, cancel } => {
                let _ = reporter.change(|state| {
                    state.committed =
                        !matches!(cancel, Cancel::Now | Cancel::Undo);
                    if !state.cancel_requested {
                        state.status = phase_status(phase, doing);
                    }
                });
            }
            Event::Package {
                package,
                version,
                state,
                ..
            } => {
                let Some((info, status)) = package_state(state, doing) else {
                    continue;
                };
                let removed = doing == "uninstall";
                let default = default_registry.as_deref();
                if let Some(id) = told_id(&package, &version, removed, default)
                {
                    reporter.package_is(&id, info, status);
                }
            }
            Event::End {
                changed,
                code,
                message,
                ..
            } => {
                outcome = Some(Outcome {
                    changed,
                    code: code.unwrap_or(Code::Failed),
                    message
                });
            }
            _ => {}
        }
    }
    outcome
}

/// The `PkStatusEnum` value for the `phase` of `zoi <doing>`.
fn phase_status(phase: Phase, doing: &str) -> u32 {
    match phase {
        Phase::Sync => status::REFRESH_CACHE,
        Phase::Resolve => status::DEP_RESOLVE,
        Phase::Download => status::DOWNLOAD,
        Phase::Verify => status::SIG_CHECK,
        Phase::Change => match doing {
            "uninstall" => status::REMOVE,
            "update" => status::UPDATE,
            _ => status::INSTALL
        },
        Phase::Undo | Phase::Finish => status::CLEANUP,
        Phase::Other => status::RUNNING
    }
}

/// The `PkInfoEnum` and `PkStatusEnum` values for a package `zoi <doing>`
/// tells is in `state`; `None` when there is nothing to tell a client.
fn package_state(state: State, doing: &str) -> Option<(u32, u32)> {
    match state {
        State::Download => Some((info::DOWNLOADING, status::DOWNLOAD)),
        State::Install if doing == "update" => {
            Some((info::UPDATING, status::UPDATE))
        }
        State::Install => Some((info::INSTALLING, status::INSTALL)),
        State::Remove => Some((info::REMOVING, status::REMOVE)),
        State::Done => Some((info::FINISHED, status::FINISHED)),
        State::Ready | State::Failed | State::Other => None
    }
}

/// The id of the `package` that `zoi` names as a source
/// (`#handle@repo/name:sub`), at its full `version`: an installed one's when
/// it is `removed`, else an available one's.
fn told_id(
    package: &str,
    version: &str,
    removed: bool,
    default_registry: Option<&str>
) -> Option<String> {
    let (handle, path) = package.strip_prefix('#')?.split_once('@')?;
    let (repo, name) = path.rsplit_once('/')?;
    let (name, sub) = match name.split_once(':') {
        Some((name, sub)) => (name, Some(sub)),
        None => (name, None)
    };
    let (_, version) = zoi_core::version::split_epoch(version);
    let (version, _) = zoi_core::version::split_revision(version);
    let data = if removed {
        installed_data(repo)
    } else {
        let added = (default_registry != Some(handle)).then_some(handle);
        repository_data(added, repo)
    };
    Some(package_id(name, sub, version, &data))
}

/// The `PkErrorEnum` value for why `zoi` failed; `None` when it does not know
/// itself.
fn failure_code(code: Code) -> Option<u32> {
    Some(match code {
        Code::Cancelled => error_code::TRANSACTION_CANCELLED,
        Code::Offline => error_code::NO_NETWORK,
        Code::Download | Code::NotPublished => {
            error_code::PACKAGE_DOWNLOAD_FAILED
        }
        Code::Verification => error_code::GPG_FAILURE,
        Code::NotFound => error_code::PACKAGE_NOT_FOUND,
        Code::NotInstalled => error_code::PACKAGE_NOT_INSTALLED,
        Code::Dependencies => error_code::DEP_RESOLUTION_FAILED,
        Code::Conflict => error_code::PACKAGE_CONFLICTS,
        Code::FileConflict => error_code::FILE_CONFLICTS,
        Code::NoSpace => error_code::NO_SPACE_ON_DEVICE,
        Code::Permission => error_code::NOT_AUTHORIZED,
        Code::Busy => error_code::CANNOT_GET_LOCK,
        Code::Vulnerable => error_code::PACKAGE_INSTALL_BLOCKED,
        Code::Protected => error_code::CANNOT_REMOVE_SYSTEM_PACKAGE,
        Code::Failed => return None
    })
}

/// A failure carrying the `PackageKit` error code that describes it.
///
/// Carried through `anyhow` so the worker can recover the code with a downcast
/// and emit the right `ErrorCode` signal. Returning a bare string would leave
/// every failure indistinguishable to a frontend.
#[derive(Debug)]
struct PkError {
    /// `PkErrorEnum` value.
    code: u32,
    /// Human readable detail.
    message: String
}

impl std::fmt::Display for PkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for PkError {}

/// Maps `zoi`'s messages onto the closest `PkErrorEnum` value, for failures
/// it has no code for ([`failure_code`]).
///
/// Deliberately coarse. A wrong-but-close code makes a frontend offer the wrong
/// remedy, so only unambiguous cases are classified and everything else falls
/// through to `TRANSACTION_ERROR`.
fn classify_failure(output: &str) -> u32 {
    let lower = output.to_lowercase();

    if lower.contains("not found") || lower.contains("no such package") {
        error_code::PACKAGE_NOT_FOUND
    } else if lower.contains("not installed") {
        error_code::PACKAGE_NOT_INSTALLED
    } else if lower.contains("already installed") {
        error_code::PACKAGE_ALREADY_INSTALLED
    } else if lower.contains("signature")
        || lower.contains("gpg")
        || lower.contains("pgp")
    {
        error_code::GPG_FAILURE
    } else if lower.contains("conflict")
        || lower.contains("dependenc")
        || lower.contains("resolve")
        || lower.contains("unsatisfiable")
    {
        // Conflicts and unsatisfiable dependencies are the same class of
        // failure from a client's point of view: the request cannot be
        // satisfied as specified.
        error_code::DEP_RESOLUTION_FAILED
    } else if lower.contains("advisor") || lower.contains("vulnerab") {
        error_code::PACKAGE_FAILED_TO_INSTALL
    } else if lower.contains("failed to remove") || lower.contains("uninstall")
    {
        error_code::PACKAGE_FAILED_TO_REMOVE
    } else if lower.contains("no space") || lower.contains("disk full") {
        error_code::NO_SPACE_ON_DEVICE
    } else {
        error_code::TRANSACTION_ERROR
    }
}

/// Tells every client that the installed packages, and with them the updates
/// there are, changed.
fn announce_changed_packages(reporter: &Reporter) {
    reporter.announce("InstalledChanged");
    reporter.announce("UpdatesChanged");
}

/// Installs `packages`, which a client named by `ids` (none for files).
fn do_install(
    packages: &[String],
    ids: &[String],
    reporter: &Reporter
) -> Result<()> {
    if packages.is_empty() {
        return Ok(());
    }
    validate_package_names(packages)?;

    reporter.set_status(status::DOWNLOAD);
    for id in ids {
        reporter.touch(id, info::INSTALLING);
    }

    // What is installed is noted first, so what the install changed (a
    // new kernel, say) can be told apart afterwards.
    let before = installed_system_packages();
    run_zoi(&zoi_argv("install", &[], packages), reporter)?;
    report_restarts(&before, reporter);
    invalidate_offline_update();
    announce_changed_packages(reporter);
    Ok(())
}

/// The installed system-scope packages: what [`report_restarts`] compares.
///
/// Empty on any failure: the only consequence is that no restart is
/// suggested, a better outcome than a spurious reboot prompt.
fn installed_system_packages() -> Vec<zoi_core::types::InstallManifest> {
    zoi_resolver::local::get_installed_packages()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.scope == zoi::Scope::System)
        .collect()
}

/// The ids of the packages of `after` that are new or changed since
/// `before` and only take effect after a reboot
/// ([`zoi_system::reboot::package_needs_reboot`]: a kernel, found by its
/// module tree, firmware, microcode, systemd, the C library, D-Bus).
fn restart_ids(
    before: &[zoi_core::types::InstallManifest],
    after: &[zoi_core::types::InstallManifest]
) -> Vec<String> {
    after
        .iter()
        .filter(|m| {
            !before.iter().any(|b| {
                b.name == m.name
                    && b.sub_package == m.sub_package
                    && b.repo == m.repo
                    && b.epoch == m.epoch
                    && b.version == m.version
                    && b.revision == m.revision
            })
        })
        .filter(|m| {
            zoi_system::reboot::package_needs_reboot(
                &m.name,
                &m.installed_files
            )
        })
        .map(installed_id)
        .collect()
}

/// Emits `RequireRestart(system)` for each package the transaction
/// installed or upgraded that needs a reboot (see [`restart_ids`]), so a
/// frontend offers the restart rather than rebooting on its own.
fn report_restarts(
    before: &[zoi_core::types::InstallManifest],
    reporter: &Reporter
) {
    for id in restart_ids(before, &installed_system_packages()) {
        reporter.require_restart(restart::SYSTEM, &id);
    }
}

/// Drops a prepared offline update after the packages changed live: it
/// was worked out against what was installed before.
fn invalidate_offline_update() {
    let root = std::path::Path::new("/");
    if zoi_system::offline::is_prepared(root) {
        if let Err(e) = zoi_system::offline::clear_prepared(root) {
            eprintln!(
                "Warning: could not drop the prepared offline update: {e:#}"
            );
        }
        offline_changed();
    }
}

/// Removes the packages `ids` name and, with `allow_deps`, the packages
/// depending on them (see [`removal_plan`]). The dependencies nothing needs
/// any more go too when `autoremove` is set (`zoi uninstall --recursive`),
/// else when the `clean_requirements_on_remove` setting is on (the default).
fn do_remove(
    ids: &[String],
    allow_deps: bool,
    autoremove: bool,
    reporter: &Reporter
) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    reporter.set_status(status::DEP_RESOLVE);
    let plan = removal_plan(ids, allow_deps)?;
    // Without the version, which would only remove that build and activate an
    // older stored one.
    let sources: Vec<String> = plan
        .iter()
        .map(zoi::pkg::uninstall::unversioned_manifest_source)
        .collect();
    validate_package_names(&sources)?;

    reporter.set_status(status::REMOVE);
    for manifest in &plan {
        let (info, id, _) = removing_entry(manifest);
        reporter.touch(&id, info);
    }

    let flags: &[&str] = if autoremove { &["--recursive"] } else { &[] };
    run_zoi(&zoi_argv("uninstall", flags, &sources), reporter)?;
    invalidate_offline_update();
    announce_changed_packages(reporter);
    Ok(())
}

/// Updates `packages`, which a client named by `ids`, or everything when
/// none are named.
///
/// An empty package list is what a "Update all" button sends, and mapping it to
/// `zoi update --all` is what makes `update --all` the distribution upgrade
/// path over `PackageKit` as well as from the CLI.
fn do_update(
    packages: &[String],
    ids: &[String],
    reporter: &Reporter
) -> Result<()> {
    let argv = if packages.is_empty() {
        zoi_argv("update", &["--all"], &[])
    } else {
        validate_package_names(packages)?;
        for id in ids {
            reporter.touch(id, info::UPDATING);
        }
        zoi_argv("update", &[], packages)
    };

    reporter.set_status(status::UPDATE);
    let before = installed_system_packages();
    run_zoi(&argv, reporter)?;
    report_restarts(&before, reporter);
    invalidate_offline_update();
    announce_changed_packages(reporter);
    Ok(())
}

/// Prepares an offline update (`UpdatePackages` or `UpgradeSystem` with
/// `ONLY_DOWNLOAD`): downloads and verifies the updates' archives
/// (`zoi update --all --download-only`) and records the update as prepared
/// ([`zoi_system::offline`]), for `Offline.Trigger` to install at the next
/// boot. `ids` are the `PackageKit` ids the desktop asked for; empty for
/// every update.
///
/// The registries are copied first, and the updates resolved with the copy
/// now and at that boot: a sync in between changes nothing about them. One
/// update is prepared at a time, as there is one place for the copy.
fn do_prepare_offline(ids: &[String], reporter: &Reporter) -> Result<()> {
    use zoi_system::offline;

    /// Held while an update is prepared.
    static PREPARING: Mutex<()> = Mutex::new(());

    let sources = update_sources(ids);
    validate_package_names(&sources)?;
    reporter.set_status(status::WAIT);
    let _preparing = wait_for(&PREPARING, || reporter.cancel_requested())
        .ok_or_else(cancelled)?;
    reporter.set_status(status::DOWNLOAD);
    for id in ids {
        reporter.touch(id, info::DOWNLOADING);
    }
    let root = std::path::Path::new("/");
    let registries = offline::new_registries(root)?;
    let copied = copy_what_was_read(
        || {
            // A sync is a process of its own.
            zoi_core::utils::invalidate_run_caches();
            update_candidates()
        },
        || {
            let registries = offline::new_registries(root)?;
            let synced = zoi_core::utils::get_db_root()?;
            zoi_sync::copy_registries(&synced, &registries)
        }
    );
    let updates = match copied {
        Ok(updates) => updates,
        Err(e) => {
            // A full disk is not to stay full of them.
            let _ = offline::new_registries(root);
            return Err(
                e.context("Failed to copy the registries for the update")
            );
        }
    };
    let all = names_every_update(ids, &updates);
    // Everything is downloaded even for a few ids: what they need comes
    // along, and the cache keeps the rest for later.
    let downloaded = run_zoi_with(
        &zoi_argv("update", &["--all", "--download-only"], &[]),
        Some(&registries),
        reporter
    );
    let package_ids = if ids.is_empty() {
        updates
            .into_iter()
            .filter(|(info, _, _)| *info != info::BLOCKED)
            .map(|(_, id, _)| id)
            .collect()
    } else {
        ids.to_vec()
    };
    let nothing = || PkError {
        code: error_code::NO_PACKAGES_TO_UPDATE,
        message: "There are no updates to prepare.".to_string()
    };
    if let Err(e) = downloaded.and_then(|()| {
        if package_ids.is_empty() {
            return Err(nothing().into());
        }
        Ok(())
    }) {
        // They are large, and of no use without the archives.
        let _ = offline::new_registries(root);
        return Err(e);
    }
    offline::keep_registries(root)?;
    offline::write_prepared(
        root,
        &offline::OfflinePlan {
            package_ids,
            all,
            sources,
            prepared_at: jiff::Timestamp::now().to_string()
        }
    )?;
    offline_changed();
    Ok(())
}

/// Locks `mutex` once nobody else has it. `None` when `cancelled` says so
/// before that.
fn wait_for(
    mutex: &Mutex<()>,
    cancelled: impl Fn() -> bool
) -> Option<std::sync::MutexGuard<'_, ()>> {
    use std::sync::TryLockError;

    loop {
        if cancelled() {
            return None;
        }
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            // It guards files, which are made anew.
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

/// Copies something with `copy` and returns what `read` finds in it, which
/// reads the original: when that changed meanwhile, both are done again.
///
/// # Errors
///
/// Returns an error if copying fails, or the original keeps changing.
fn copy_what_was_read<T: PartialEq>(
    mut read: impl FnMut() -> T,
    mut copy: impl FnMut() -> Result<()>
) -> Result<T> {
    let mut before = read();
    for _ in 0..5 {
        copy()?;
        let after = read();
        if after == before {
            return Ok(after);
        }
        before = after;
    }
    anyhow::bail!("They keep changing; try again after the sync")
}

/// Whether `ids` are all of `updates` ([`update_candidates`]) that can be
/// installed, or none: then everything is updated, in one transaction, rather
/// than each package in its own.
fn names_every_update(
    ids: &[String],
    updates: &[(u32, String, String)]
) -> bool {
    ids.is_empty()
        || updates
            .iter()
            .filter(|(info, _, _)| *info != info::BLOCKED)
            .all(|(_, id, _)| ids.contains(id))
}

/// Refreshes registry metadata.
///
/// Never with `--force`, whatever the client asked: that accepts a registry
/// state older than the one there is, which is an administrator's decision,
/// and any local user may refresh. A sync always asks the registries, so
/// there is no cached answer to skip.
fn do_refresh_cache(reporter: &Reporter) -> Result<()> {
    reporter.set_status(status::REFRESH_CACHE);
    run_zoi(&zoi_argv("sync", &[], &[]), reporter)
}

/// Installs local package files.
fn do_install_files(paths: &[String], reporter: &Reporter) -> Result<()> {
    validate_file_paths(paths)?;
    do_install(paths, &[], reporter)
}

/// The name of the Zoi package an `installed_dependencies` entry refers
/// to; `None` for a dependency on another package manager.
///
/// Entries are written as the resolver writes them (`@core/name@>=1`,
/// `name:sub`, `#handle@repo/name:sub@version`, optionally `zoi:`-prefixed)
/// or name another manager (`native:openssl`, `cargo:ripgrep`). Zoi's own
/// dependency parser tells them apart: only a known manager's name before
/// the colon makes it another manager's.
fn dependency_name(dep: &str) -> Option<String> {
    let parsed = zoi::pkg::dependencies::parse_dependency_string(dep).ok()?;
    if parsed.manager != "zoi" {
        return None;
    }
    zoi_resolver::resolve::parse_source_string(parsed.package)
        .ok()
        .map(|request| request.name)
}

/// Whether installed package `manifest` depends on `name`.
fn depends_on_name(
    manifest: &zoi_core::types::InstallManifest,
    name: &str
) -> bool {
    manifest
        .installed_dependencies
        .iter()
        .any(|dep| dependency_name(dep).as_deref() == Some(name))
}

/// What removing `ids` removes: the packages themselves and, with
/// `allow_deps`, every installed package depending on them. Without
/// `allow_deps` a package something else needs is refused, as the
/// specification says, rather than removed and leaving its dependents
/// broken.
fn removal_plan(
    ids: &[String],
    allow_deps: bool
) -> Result<Vec<zoi_core::types::InstallManifest>> {
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let mut targets: Vec<zoi_core::types::InstallManifest> = Vec::new();
    for raw in ids {
        let wanted = PkId::parse(raw);
        let Some(manifest) = installed.iter().find(|m| wanted.matches(m))
        else {
            return Err(PkError {
                code: error_code::PACKAGE_NOT_INSTALLED,
                message: format!("{} is not installed", wanted.name)
            }
            .into());
        };
        if !targets.iter().any(|t| same_package(t, manifest)) {
            targets.push(manifest.clone());
        }
    }
    let installed = zoi::pkg::uninstall::plan::Installed::new(installed)?;
    loop {
        let needed = targets.iter().find_map(|target| {
            let dependents = installed.needed_by(target, &targets);
            (!dependents.is_empty()).then(|| (target.name.clone(), dependents))
        });
        let Some((needed, dependents)) = needed else {
            break;
        };
        if !allow_deps {
            return Err(PkError {
                code: error_code::DEP_RESOLUTION_FAILED,
                message: format!(
                    "{needed} is required by {}; removing it needs allow_deps",
                    dependents
                        .iter()
                        .map(|m| m.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            .into());
        }
        targets.extend(dependents);
    }
    installed
        .protection()
        .check(&targets)
        .map_err(|e| PkError {
            code: error_code::CANNOT_REMOVE_SYSTEM_PACKAGE,
            message: format!("{e:#}")
        })?;
    Ok(targets)
}

/// The `Packages` entry for removing `manifest`.
fn removing_entry(
    manifest: &zoi_core::types::InstallManifest
) -> (u32, String, String) {
    (
        info::REMOVING,
        installed_id(manifest),
        manifest.description.clone()
    )
}

/// Answers a simulated install: the packages installing `sources` would
/// install or update, dependencies included, worked out by Zoi's resolver.
/// Nothing is downloaded or installed.
fn simulate_install(sources: &[String], reporter: &Reporter) -> Result<()> {
    validate_package_names(sources)?;
    reporter.set_status(status::DEP_RESOLVE);
    let resolution = zoi::resolve_dependency_graph(
        sources,
        &zoi::DependencyResolutionOptions {
            scope_override: Some(zoi::Scope::System),
            yes: true,
            quiet: true,
            ..Default::default()
        }
    )
    .map_err(|e| {
        let message = format!("{e:#}");
        PkError {
            code: match classify_failure(&message) {
                error_code::TRANSACTION_ERROR => {
                    error_code::DEP_RESOLUTION_FAILED
                }
                code => code
            },
            message
        }
    })?;
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let default = default_registry_handle();
    let mut entries = Vec::new();
    for node in resolution.graph.nodes.values() {
        let same_package = |m: &&zoi_core::types::InstallManifest| {
            m.name == node.pkg.name && m.sub_package == node.sub_package
        };
        if installed.iter().filter(same_package).any(|m| {
            m.version == node.version
                && m.epoch == node.pkg.epoch
                && m.revision == node.revision
        }) {
            continue;
        }
        let info = if installed.iter().any(|m| same_package(&m)) {
            info::UPDATING
        } else {
            info::INSTALLING
        };
        entries.push((
            info,
            package_id(
                &node.pkg.name,
                node.sub_package.as_deref(),
                &node.version,
                &repository_data(
                    added_registry(&node.registry_handle, default.as_deref()),
                    &node.pkg.repo
                )
            ),
            node.pkg.description.clone()
        ));
    }
    entries.sort();
    reporter.packages(entries);
    if reporter.cancel_requested() {
        return Err(cancelled());
    }
    Ok(())
}

/// Answers a simulated update of `ids` (everything when empty): the
/// updates it would install. Nothing is changed.
fn simulate_update(ids: &[String], reporter: &Reporter) -> Result<()> {
    reporter.set_status(status::QUERY);
    let wanted: Vec<PkId> = ids.iter().map(|id| PkId::parse(id)).collect();
    let entries: Vec<(u32, String, String)> = update_candidates()
        .into_iter()
        .filter(|(info, _, _)| *info != info::BLOCKED)
        .filter(|(_, id, _)| {
            let candidate = PkId::parse(id);
            wanted.is_empty()
                || wanted.iter().any(|w| {
                    w.name == candidate.name
                        && w.sub
                            .as_ref()
                            .is_none_or(|s| candidate.sub.as_ref() == Some(s))
                        && w.repo.as_ref().is_none_or(|r| {
                            candidate.repo.as_ref().is_none_or(|c| c == r)
                        })
                        && (w.registry.is_none()
                            || w.registry == candidate.registry)
                })
        })
        .map(|(_, id, summary)| (info::UPDATING, id, summary))
        .collect();
    reporter.packages(entries);
    if reporter.cancel_requested() {
        return Err(cancelled());
    }
    Ok(())
}

/// Refuses `ONLY_DOWNLOAD` where Zoi has no separate download step: it
/// has one only for updates, which prepares an offline update (see
/// [`do_prepare_offline`]; `UpdatePackages` and `UpgradeSystem` handle the
/// flag before this). `None` when the flags are fine.
fn unsupported_flags(flags: u64) -> Option<String> {
    (flags & transaction_flag::ONLY_DOWNLOAD != 0).then(|| {
        "Zoi downloads without installing only for updates (ONLY_DOWNLOAD with \
         UpdatePackages, to prepare an offline update); other archives are \
         fetched and installed in one transaction."
            .to_string()
    })
}

/// Emits the `RepoDetail` signal for every configured repository.
fn do_repo_list(reporter: &Reporter) {
    let repos = configured_repos();

    for (repo, description) in repos {
        let _ = reporter.emit(
            transaction_interface(),
            "RepoDetail",
            // (repo_id, description, enabled)
            &(repo, description, true)
        );
    }
}

/// Returns the configured repositories as `(name, description)` pairs.
fn configured_repos() -> Vec<(String, String)> {
    let Ok(cfg) = zoi_core::config::read_config() else {
        return Vec::new();
    };

    cfg.repos
        .into_iter()
        .map(|repo| (repo, String::new()))
        .collect()
}

/// Answers `GetPackages`.
///
/// Installed packages are emitted before available ones, as the specification
/// requires, so a frontend can filter incrementally while the signal streams
/// in.
fn do_get_packages(filter: u64, reporter: &Reporter) -> Result<()> {
    reporter.set_status(status::QUERY);

    let want_installed = filter_wants_installed(filter);
    let want_available = filter_wants_available(filter);

    // Neither bit set means "everything", which is the common case: most
    // frontends call GetPackages(filter::NONE) to enumerate the catalogue.
    let all = !want_installed && !want_available;

    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();

    if all || want_installed {
        reporter.packages(installed.iter().map(installed_entry).collect());
    }

    // Available-but-not-installed packages come from the registry metadata.
    if all || want_available {
        let mut entries = Vec::new();
        for pkg in available_packages() {
            // An unresolved version cannot produce a usable id.
            let Some(version) = package_version(&pkg) else {
                continue;
            };

            // Skip anything already installed at the same version; a
            // frontend showing "install firefox" for an installed Firefox
            // is confusing.
            if installed
                .iter()
                .any(|m| PkId::installed_as(m, &pkg, version))
            {
                continue;
            }

            entries.push((
                info::AVAILABLE,
                available_id(&pkg, version),
                pkg.description.clone()
            ));
        }
        reporter.packages(entries);
    }

    Ok(())
}

/// Answers `SearchNames` and `SearchDetails`.
///
/// The specification defines search as case-insensitive, with space-separated
/// terms combined with AND.
fn do_search(
    terms: &[String],
    detail: bool,
    filter: u64,
    reporter: &Reporter
) -> Result<()> {
    reporter.set_status(status::QUERY);

    let terms: Vec<String> = terms
        .join(" ")
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect();

    if terms.is_empty() {
        return Ok(());
    }

    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();

    // Installed first, per the specification.
    if filter_allows(filter, true) {
        let mut hits = Vec::new();
        for manifest in &installed {
            if matches_terms(
                &pk_name(&manifest.name, manifest.sub_package.as_deref()),
                &manifest.description,
                &terms,
                detail
            ) {
                hits.push(installed_entry(manifest));
            }
        }
        reporter.packages(hits);
    }

    if filter_allows(filter, false) {
        let mut hits = Vec::new();
        for pkg in available_packages() {
            let Some(version) = package_version(&pkg) else {
                continue;
            };
            if installed
                .iter()
                .any(|m| PkId::installed_as(m, &pkg, version))
            {
                continue;
            }
            if matches_terms(
                &pk_name(&pkg.name, pkg.sub_package.as_deref()),
                &pkg.description,
                &terms,
                detail
            ) {
                hits.push((
                    info::AVAILABLE,
                    available_id(&pkg, version),
                    pkg.description.clone()
                ));
            }
        }
        reporter.packages(hits);
    }

    Ok(())
}

/// Tests a package against search terms.
///
/// With `detail` the description is searched too; without it only the name is,
/// which is the difference between `SearchNames` and `SearchDetails`. Every
/// term must match, so "gnome power" excludes "powertop".
fn matches_terms(
    name: &str,
    description: &str,
    terms: &[String],
    detail: bool
) -> bool {
    let name = name.to_lowercase();
    let description = description.to_lowercase();

    terms.iter().all(|term| {
        name.contains(term) || (detail && description.contains(term))
    })
}

/// Answers `Resolve`: turns names (or ids) into package ids, honouring
/// the version and repository an id names and the installed filters.
///
/// Names are matched exactly first, installed packages before the
/// registry's: GNOME Software and Discover resolve the `pkgname` of every
/// `AppStream` component and match the answers by name, so an exact name
/// must never be answered with another package that merely starts with
/// it.
fn do_resolve(
    names: &[String],
    filter: u64,
    reporter: &Reporter
) -> Result<()> {
    reporter.set_status(status::QUERY);
    let entries = resolve_entries(
        names,
        filter,
        &zoi_resolver::local::get_installed_packages().unwrap_or_default(),
        &if filter_allows(filter, false) {
            available_packages()
        } else {
            Vec::new()
        }
    );
    reporter.packages(entries);
    Ok(())
}

/// The `Packages` entries answering `Resolve(names)` against `installed`
/// and `available` (see [`do_resolve`]).
fn resolve_entries(
    names: &[String],
    filter: u64,
    installed: &[zoi_core::types::InstallManifest],
    available: &[zoi_core::types::Package]
) -> Vec<(u32, String, String)> {
    let mut entries = Vec::new();

    for requested in names {
        let wanted = PkId::parse(requested);

        // An exact match first.
        if filter_allows(filter, true)
            && let Some(manifest) = installed.iter().find(|m| wanted.matches(m))
        {
            entries.push(installed_entry(manifest));
            continue;
        }

        // Then the registry.
        if let Some(pkg) =
            available.iter().find(|p| wanted.matches_available(p))
            && let Some(version) = package_version(pkg)
        {
            // Installed at that version is not "available".
            if !installed
                .iter()
                .any(|m| PkId::installed_as(m, pkg, version))
            {
                entries.push((
                    info::AVAILABLE,
                    available_id(pkg, version),
                    pkg.description.clone()
                ));
            }
            continue;
        }

        // Finally a prefix match among installed packages, which is how
        // `Resolve("fire")` finds firefox. Only for a bare name: an id
        // names one package.
        if filter_allows(filter, true)
            && wanted.version.is_none()
            && wanted.repo.is_none()
            && wanted.sub.is_none()
            && let Some(manifest) =
                installed.iter().find(|m| m.name.starts_with(&wanted.name))
        {
            entries.push(installed_entry(manifest));
        }
    }

    entries
}

/// Answers `GetUpdates`.
///
/// Runs Zoi's own update scan, so the answer is exactly what `zoi update` would
/// do. That is what makes a `PackageKit` "N updates available" badge agree with
/// the CLI.
fn do_get_updates(filter: u64, reporter: &Reporter) -> Result<()> {
    reporter.set_status(status::QUERY);
    // The entries are the newer builds, which are not installed yet.
    if filter_allows(filter, false) {
        reporter.packages(update_candidates());
    }
    Ok(())
}

/// The installed packages that have an update, as `Packages` entries for
/// the newer build (pinned ones last, as `blocked`).
fn update_candidates() -> Vec<(u32, String, String)> {
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let default = default_registry_handle();
    let mut entries = Vec::new();
    let mut blocked: Vec<(u32, String, String)> = Vec::new();
    let mut published = zoi_db::LastPublished::default();

    for manifest in &installed {
        let source = if let Some(sub) = &manifest.sub_package {
            format!(
                "#{}@{}/{}:{}",
                manifest.registry_handle, manifest.repo, manifest.name, sub
            )
        } else {
            format!(
                "#{}@{}/{}",
                manifest.registry_handle, manifest.repo, manifest.name
            )
        };

        let Ok((new_pkg, new_version, _, _, _, _, _)) =
            zoi_resolver::resolve::resolve_package_and_version(
                &source,
                Some(manifest.scope),
                true,
                false
            )
        else {
            // The registry no longer offers this package at all, which for a
            // rolling distribution means it was renamed or dropped.
            continue;
        };

        // While the newest build is not published, an update takes the last
        // one that is.
        let instead = published.instead_of_newest(
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            manifest.sub_package.as_deref()
        );
        let new_build = instead.as_deref().map_or_else(
            || {
                zoi_core::version::FullVersion::new(
                    new_pkg.epoch,
                    &new_version,
                    &new_pkg.revision
                )
            },
            zoi_core::version::FullVersion::parse
        );

        // Only a newer build is an update (epoch, then version, then
        // revision). A new revision of the same version is one too.
        if !zoi_core::version::is_newer(
            zoi_core::version::FullVersion::new(
                manifest.epoch,
                &manifest.version,
                &manifest.revision
            ),
            new_build
        ) {
            continue;
        }

        let id = package_id(
            &manifest.name,
            manifest.sub_package.as_deref(),
            new_build.version,
            &repository_data(
                added_registry(&manifest.registry_handle, default.as_deref()),
                &manifest.repo
            )
        );

        // An update a pin holds back is reported as `blocked` rather than
        // omitted. The specification reserves this for "an update exists but
        // cannot be installed", which is exactly a pin: hiding it would make
        // an administrator think they are up to date when they are not.
        if zoi_core::pin::is_pinned(&source).unwrap_or(false)
            || zoi_core::pin::is_pinned(&manifest.name).unwrap_or(false)
        {
            blocked.push((
                info::BLOCKED,
                id,
                format!(
                    "Pinned to {}; run 'zoi unpin' to receive updates.",
                    manifest.version
                )
            ));
            continue;
        }

        // Severity comes from Zoi's own advisory data, so a frontend can rank
        // a security update above a routine one.
        let info =
            update_info_from_advisories(&advisories_fixed(manifest, new_build))
                .unwrap_or(info::NORMAL);

        entries.push((info, id, manifest.description.clone()));
    }

    // Blocked entries come last so a frontend's "important" filter keeps them
    // out of the default view while the count still reflects reality.
    entries.extend(blocked);
    entries
}

/// Answers `GetDetails`, emitting one `Details` signal per package (see
/// [`package_details`]).
fn do_get_details(package_ids: &[String], reporter: &Reporter) -> Result<()> {
    reporter.set_status(status::QUERY);

    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let available = available_packages();

    for raw in package_ids {
        let details = package_details(raw, &installed, &available);
        let _ = reporter.emit(transaction_interface(), "Details", &details);
    }

    Ok(())
}

/// The homepage of the registry package `entry`, from the recipe as the sync
/// evaluated it: the index lists none.
fn homepage(entry: &zoi_core::types::Package) -> Option<String> {
    let handle = entry
        .registry_handle
        .clone()
        .or_else(default_registry_handle)
        .filter(|handle| has_index(handle))?;
    zoi_db::get_indexed_package(&handle, &entry.repo, &entry.name)
        .ok()
        .flatten()?
        .website
}

/// The registry package `wanted` names, at whatever version it has now.
fn registry_entry<'a>(
    wanted: &PkId,
    available: &'a [zoi_core::types::Package]
) -> Option<&'a zoi_core::types::Package> {
    let any_version = PkId {
        version: None,
        ..wanted.clone()
    };
    available.iter().find(|p| any_version.matches_available(p))
}

/// The dictionary of a `Details` signal for the package `raw` names.
///
/// It always carries every documented key. A frontend renders its panel
/// straight from this map, and a missing key leaves a blank field with no
/// indication that anything went wrong. The id and the description are in it
/// twice: the interface's documentation names them `package_id` and `detail`,
/// `PackageKit`'s own daemon sends, and its client libraries read,
/// `package-id` and `description`.
fn package_details(
    raw: &str,
    installed: &[zoi_core::types::InstallManifest],
    available: &[zoi_core::types::Package]
) -> HashMap<String, OwnedVariant> {
    let wanted = PkId::parse(raw);
    // The registry metadata is consulted for every package, installed or
    // not, because licence and homepage live there: `InstallManifest` records
    // neither.
    let entry = registry_entry(&wanted, available);
    let mut id = raw.trim().to_string();
    let mut summary = String::new();
    let mut size = 0u64;
    if let Some(manifest) = installed.iter().find(|m| wanted.matches(m)) {
        id = installed_id(manifest);
        summary.clone_from(&manifest.description);
        size = manifest.installed_size.unwrap_or(0);
    } else if let Some(pkg) = entry
        && let Some(version) = package_version(pkg)
    {
        id = available_id(pkg, version);
        summary.clone_from(&pkg.description);
    }
    let license = entry.map_or("", |pkg| pkg.license.as_str());
    let url = entry.and_then(homepage).unwrap_or_default();

    let mut details: HashMap<String, OwnedVariant> = HashMap::new();
    for (key, value) in [
        ("package-id", id.as_str()),
        ("package_id", id.as_str()),
        ("license", license),
        ("description", summary.as_str()),
        ("detail", summary.as_str()),
        ("url", url.as_str()),
        ("summary", summary.as_str())
    ] {
        details.insert(key.to_string(), owned_str(value));
    }
    details.insert("group".to_string(), OwnedVariant::from(info::UNKNOWN));
    details.insert("size".to_string(), OwnedVariant::from(size));
    details
}

/// Answers `GetUpdateDetail`: what the updates `package_ids` change, as far as
/// Zoi knows, which is the security advisories they fix.
fn do_get_update_detail(
    package_ids: &[String],
    reporter: &Reporter
) -> Result<()> {
    reporter.set_status(status::QUERY);
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let available = available_packages();
    let mut details = Vec::new();
    for raw in package_ids {
        // The id has the version of the update.
        let wanted = PkId {
            version: None,
            ..PkId::parse(raw)
        };
        let Some(manifest) = installed.iter().find(|m| wanted.matches(m))
        else {
            continue;
        };
        let entry = registry_entry(&wanted, &available);
        let version = PkId::parse(raw).version;
        let fixed = version.map_or_else(Vec::new, |version| {
            let (epoch, revision) = entry.map_or((manifest.epoch, "1"), |p| {
                (p.epoch, p.revision.as_str())
            });
            advisories_fixed(
                manifest,
                zoi_core::version::FullVersion::new(epoch, &version, revision)
            )
        });
        details.push(update_detail(
            raw.trim(),
            manifest,
            &fixed,
            entry.and_then(homepage)
        ));
    }
    let _ =
        reporter.emit(transaction_interface(), "UpdateDetails", &(details,));
    Ok(())
}

/// The `UpdateDetails` record of the update `id` of `manifest`, which fixes
/// `advisories`.
fn update_detail(
    id: &str,
    manifest: &zoi_core::types::InstallManifest,
    advisories: &[zoi_core::types::Advisory],
    website: Option<String>
) -> UpdateDetail {
    let text = advisories
        .iter()
        .map(|a| {
            let text = format!("{}: {}", a.id, a.summary);
            if a.description.trim().is_empty() {
                text
            } else {
                format!("{text}\n\n{}", a.description.trim())
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let references = advisories
        .iter()
        .flat_map(|a| a.references.iter().flatten().cloned())
        .collect();
    let restart = if zoi_system::reboot::package_needs_reboot(
        &manifest.name,
        &manifest.installed_files
    ) {
        restart::SYSTEM
    } else {
        restart::NONE
    };
    (
        id.to_string(),
        vec![installed_id(manifest)],
        Vec::new(),
        website.into_iter().collect(),
        Vec::new(),
        references,
        restart,
        text,
        String::new(),
        // PkUpdateStateEnum: unknown.
        0,
        String::new(),
        String::new()
    )
}

/// Answers `GetFiles`, emitting one `Files` signal per package.
fn do_get_files(package_ids: &[String], reporter: &Reporter) -> Result<()> {
    reporter.set_status(status::QUERY);

    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();

    for raw in package_ids {
        let wanted = PkId::parse(raw);
        let manifest = installed.iter().find(|m| wanted.matches(m));

        let id = manifest.map_or_else(|| raw.trim().to_string(), installed_id);

        // Manifest paths carry Zoi's `${usrroot}` style placeholders, which
        // mean nothing to a client. They are stripped so a frontend can
        // offer to open the file.
        let files: Vec<String> = manifest
            .map(|m| {
                m.installed_files
                    .iter()
                    .map(|f| f.replace("${usrroot}", ""))
                    .collect()
            })
            .unwrap_or_default();

        let _ = reporter.emit(transaction_interface(), "Files", &(id, files));
    }

    Ok(())
}

/// Answers `GetDistroUpgrades`, which is always empty.
///
/// A `ZoiOS` distribution is expected to be rolling or registry-managed, so a
/// package update *is* the distribution upgrade. Emitting nothing makes a
/// frontend hide its "distribution upgrade" affordance instead of offering a
/// path that does not exist.
fn do_get_distro_upgrades(reporter: &Reporter) -> Result<()> {
    reporter.set_status(status::QUERY);
    Ok(())
}

/// How long the answer to the call that starts a worker can take.
const ANSWER_TIME: std::time::Duration = std::time::Duration::from_millis(20);

/// Spawns a worker thread and reports the outcome through signals.
///
/// Every transaction method funnels through here. Centralising it is what
/// guarantees the `Finished` signal is emitted exactly once and that a failure
/// always produces an `ErrorCode` first, which a frontend needs to show
/// something meaningful.
fn spawn<F>(reporter: &Reporter, work: F)
where
    F: FnOnce(&Reporter) -> Result<()> + Send + 'static
{
    // Cloned so the thread owns its own handle. `Reporter` is a cheap handle
    // over shared state, not the state itself.
    let worker = reporter.clone();
    let begun = Instant::now();

    std::thread::spawn(move || {
        // A `zoi` run elsewhere since (a sync, an install) is not seen
        // through what this process remembers from earlier.
        zoi_core::utils::invalidate_run_caches();
        worker.set_status(status::RUNNING);

        let outcome = if worker.cancel_requested() {
            Err(cancelled())
        } else {
            work(&worker)
        };
        // The call has to be answered first: clients ignore a `Finished` that
        // comes before the answer, and wait for good.
        std::thread::sleep(ANSWER_TIME.saturating_sub(begun.elapsed()));

        // A cancellation is reported as cancelled rather than failed: the user
        // asked for it, so it is not an error condition. A change to the
        // system is only reported cancelled when `zoi` was not started, or
        // says that it stopped; else it reports what actually happened. A query
        // cancelled while it ran is reported cancelled: it changed nothing.
        let mutating = worker.state.lock().is_ok_and(|s| s.mutating);
        let was_cancelled = match &outcome {
            Err(e) => e
                .downcast_ref::<PkError>()
                .is_some_and(|p| p.code == error_code::TRANSACTION_CANCELLED),
            Ok(()) => !mutating && worker.cancel_requested()
        };
        if was_cancelled {
            if worker.change(TransactionState::finish) != Some(true) {
                return;
            }
            let runtime = worker.elapsed_ms();
            let _ = worker.emit(
                transaction_interface(),
                "Finished",
                &(exit::CANCELLED, runtime)
            );
            return;
        }

        match outcome {
            Ok(()) => worker.succeed(),
            Err(e) => {
                // Recover the classified code so the client gets a specific
                // `ErrorCode` rather than a generic one.
                let code = e
                    .downcast_ref::<PkError>()
                    .map_or(error_code::TRANSACTION_ERROR, |p| p.code);
                worker.fail(code, e.to_string());
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Authorization
//
// Every mutating method is authorized against polkit for the *calling* bus
// name, with the same action ids upstream PackageKit uses. The daemon runs as
// root and the system bus lets any local user call it, so without this any
// user could install or remove system packages.
// ---------------------------------------------------------------------------

/// Returns the Unix uid owning a bus connection, if the bus will tell.
async fn caller_uid(conn: &Connection, sender: &str) -> Option<u32> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixUser",
            &(sender,)
        )
        .await
        .ok()?;
    let body = reply.body();
    body.deserialize::<u32>().ok()
}

/// Asks polkit whether `sender` may perform `action_id`.
///
/// Returns `(is_authorized, is_challenge)`. With `interactive` set polkit may
/// prompt the user through their session's authentication agent, so this can
/// take as long as the user takes to type a password.
async fn polkit_check(
    conn: &Connection,
    sender: &str,
    action_id: &str,
    interactive: bool
) -> Result<(bool, bool)> {
    let mut subject_details: HashMap<&str, OwnedVariant> = HashMap::new();
    subject_details.insert("name", owned_str(sender));
    let subject = ("system-bus-name", subject_details);
    let details: HashMap<&str, &str> = HashMap::new();
    let flags = if interactive {
        POLKIT_ALLOW_USER_INTERACTION
    } else {
        0
    };

    let reply = conn
        .call_method(
            Some(POLKIT_BUS_NAME),
            POLKIT_AUTHORITY_PATH,
            Some(POLKIT_AUTHORITY_IFACE),
            "CheckAuthorization",
            &(subject, action_id, details, flags, "")
        )
        .await
        .context("polkit CheckAuthorization failed")?;

    let body = reply.body();
    let (authorized, challenge, _details): (
        bool,
        bool,
        HashMap<String, String>
    ) = body
        .deserialize()
        .context("Malformed polkit CheckAuthorization reply")?;
    Ok((authorized, challenge))
}

/// Builds the `NOT_AUTHORIZED` error reported to a client.
fn not_authorized(message: String) -> anyhow::Error {
    PkError {
        code: error_code::NOT_AUTHORIZED,
        message
    }
    .into()
}

/// Whether the client lets polkit ask the user for a password: unless it
/// said `interactive=false`, as a refresh in the background does.
fn allows_interaction(hints: &[String]) -> bool {
    !hints.iter().any(|hint| hint == "interactive=false")
}

/// Authorizes `sender` for `action_id`. With `interactive`, polkit may ask
/// the user to authenticate.
///
/// Root callers are always allowed. Anything that cannot be positively
/// authorized - no sender, polkit unreachable, a malformed reply, or a denial
/// - is refused: failing closed is the only safe default for a root daemon.
async fn authorize_sender(
    conn: &Connection,
    sender: Option<&str>,
    action_id: &str,
    interactive: bool
) -> Result<()> {
    let Some(sender) = sender else {
        return Err(not_authorized(
            "The request carried no sender to authorize".to_string()
        ));
    };

    if caller_uid(conn, sender).await == Some(0) {
        return Ok(());
    }

    match polkit_check(conn, sender, action_id, interactive).await {
        Ok((true, _)) => Ok(()),
        Ok((false, _)) => Err(not_authorized(format!(
            "Not authorized to perform {action_id}"
        ))),
        Err(e) => Err(not_authorized(format!(
            "Could not verify authorization for {action_id}: {e:#}"
        )))
    }
}

/// Maps a non-interactive polkit answer onto `PkAuthorizeEnum`.
fn authorize_result(authorized: bool, challenge: bool) -> u32 {
    if authorized {
        authorize::YES
    } else if challenge {
        authorize::INTERACTIVE
    } else {
        authorize::NO
    }
}

/// Returns the unique bus name a method call came from.
fn header_sender(header: &zbus::message::Header<'_>) -> Option<String> {
    header.sender().map(|s| s.as_str().to_string())
}

/// Refuses a caller other than `owner`, who created the transaction. Its
/// path is easy to guess and listed by `GetTransactionList`.
fn check_owner(owner: &str, caller: Option<&str>) -> zbus::fdo::Result<()> {
    if caller == Some(owner) {
        return Ok(());
    }
    Err(zbus::fdo::Error::AccessDenied(
        "This transaction belongs to another client".to_string()
    ))
}

// ---------------------------------------------------------------------------
// Root object: org.freedesktop.PackageKit at /org/freedesktop/PackageKit
// ---------------------------------------------------------------------------

/// The root object.
///
/// Holds only the shared table of live transactions; every method here is
/// either a property or a factory.
struct PackageKitRoot {
    /// Live transaction states, keyed by object path.
    transactions: Arc<Mutex<HashMap<String, Arc<Mutex<TransactionState>>>>>,
    /// Monotonic source of unique transaction ids.
    counter: Arc<AtomicU32>
}

impl PackageKitRoot {
    /// Builds the root with an empty transaction table.
    fn new() -> Self {
        Self {
            transactions: Arc::new(Mutex::new(HashMap::new())),
            counter: Arc::new(AtomicU32::new(0))
        }
    }

    /// Allocates an unused object path for a new transaction.
    ///
    /// The counter is monotonic rather than random so ids sort chronologically,
    /// which makes the `TransactionListChanged` sequence readable in a bus
    /// monitor.
    fn new_transaction_path(
        &self
    ) -> Result<(String, Arc<Mutex<TransactionState>>)> {
        // Reuse is impossible with a monotonic counter, but a stale entry could
        // survive a daemon restart that left the object server populated.
        let id = self.counter.fetch_add(1, Ordering::SeqCst);
        let path = format!("{ROOT_PATH}/{id:x}");

        if let Ok(existing) = self.transactions.lock()
            && existing.contains_key(&path)
        {
            bail!("Transaction path {path} is already in use");
        }

        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));

        // Collected outside the lock, because dropping an exported interface is
        // async in zbus 6 and blocking on it while holding the table would put
        // a lock across an await point, where the object server may want the
        // same lock to answer the call that got us here.
        let mut expired = Vec::new();
        if let Ok(mut table) = self.transactions.lock() {
            // Reclaim what is done or was never used. Unbounded growth would
            // otherwise leak one object path per transaction forever.
            let now = Instant::now();
            expired.extend(
                table
                    .iter()
                    .filter(|(_, tx)| {
                        tx.lock().is_ok_and(|s| s.is_expired(now))
                    })
                    .map(|(path, _)| path.clone())
            );
            for path in &expired {
                table.remove(path);
            }

            table.insert(path.clone(), state.clone());
        }

        // Drop the exported interfaces so the object paths stop resolving,
        // otherwise a reused path would answer with a stale transaction.
        if !expired.is_empty()
            && let Ok(conn) = dbus_connection()
        {
            for path in expired {
                let _ = async_io::block_on(
                    conn.object_server()
                        .remove::<PackageKitTransaction, _>(path.as_str())
                );
            }
        }

        Ok((path, state))
    }

    /// Returns the live transaction object paths.
    fn transaction_paths(&self) -> Vec<String> {
        self.transactions
            .lock()
            .map(|t| {
                let mut paths: Vec<String> = t.keys().cloned().collect();
                paths.sort_by_key(|p| {
                    p.rsplit('/').next().unwrap_or("").to_string()
                });
                paths
            })
            .unwrap_or_default()
    }

    /// Emits a root-level signal from the caller's thread.
    fn emit_root(&self, signal: &str) {
        let Ok(conn) = dbus_connection() else {
            return;
        };
        let Ok(emitter) = SignalEmitter::new(&conn, ROOT_PATH) else {
            return;
        };

        match signal {
            // These take no arguments.
            "RestartSchedule" | "InstalledChanged" | "RepoListChanged"
            | "UpdatesChanged" => {
                let _ = async_io::block_on(emitter.emit::<_, _, _>(
                    root_interface(),
                    signal,
                    &()
                ));
            }
            "TransactionListChanged" => {
                let _ = async_io::block_on(emitter.emit::<_, _, _>(
                    root_interface(),
                    signal,
                    &(self.transaction_paths(),)
                ));
            }
            _ => {}
        }
    }
}

/// D-Bus properties and factory methods on the root object.
#[zbus::interface(name = "org.freedesktop.PackageKit")]
impl PackageKitRoot {
    /// Major interface version.
    #[zbus(property)]
    fn version_major(&self) -> u32 {
        VERSION_MAJOR
    }

    /// Minor interface version.
    #[zbus(property)]
    fn version_minor(&self) -> u32 {
        VERSION_MINOR
    }

    /// Micro interface version.
    #[zbus(property)]
    fn version_micro(&self) -> u32 {
        VERSION_MICRO
    }

    /// Backend name, e.g. `dnf`.
    #[zbus(property)]
    fn backend_name(&self) -> String {
        BACKEND_NAME.to_string()
    }

    /// Human readable backend description.
    #[zbus(property)]
    fn backend_description(&self) -> String {
        BACKEND_DESCRIPTION.to_string()
    }

    /// Backend author.
    #[zbus(property)]
    fn backend_author(&self) -> String {
        BACKEND_AUTHOR.to_string()
    }

    /// Bitfield of supported roles.
    #[zbus(property)]
    fn roles(&self) -> u64 {
        SUPPORTED_ROLES
    }

    /// Bitfield of supported package groups. None: Zoi has no group metadata.
    #[zbus(property)]
    fn groups(&self) -> u64 {
        SUPPORTED_GROUPS
    }

    /// Bitfield of supported filters.
    #[zbus(property)]
    fn filters(&self) -> u64 {
        SUPPORTED_FILTERS
    }

    /// MIME types accepted for local installs.
    #[zbus(property)]
    fn mime_types(&self) -> Vec<String> {
        MIME_TYPES
            .iter()
            .map(std::string::ToString::to_string)
            .collect()
    }

    /// Whether the backend is locked.
    ///
    /// Zoi serialises package operations through its own transaction lock, so
    /// this reports that rather than always claiming false: a frontend that
    /// believes the backend is free while a transaction holds the lock will let
    /// the user start a second one, which then fails.
    #[zbus(property)]
    fn locked(&self) -> bool {
        self.transactions.lock().is_ok_and(|t| {
            t.values().any(|state| {
                state.lock().is_ok_and(|s| {
                    s.status != status::FINISHED && s.status != status::WAIT
                })
            })
        })
    }

    /// Network state, so a frontend can offer offline mode.
    #[zbus(property)]
    fn network_state(&self) -> u32 {
        network_state()
    }

    /// Distribution identification in `id;version;arch` form.
    #[zbus(property)]
    fn distro_id(&self) -> String {
        DISTRO_ID.to_string()
    }

    /// Reports whether the caller could be authorized for an action.
    ///
    /// Root is always authorized. For anyone else polkit is asked without
    /// user interaction: an outright grant is `yes`, a grant that needs a
    /// password is `interactive`, and anything else (including polkit being
    /// unreachable) is `no`, matching what the mutating methods will enforce.
    #[zbus(name = "CanAuthorize")]
    async fn can_authorize(
        &self,
        action_id: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection
    ) -> u32 {
        let Some(sender) = header_sender(&header) else {
            return authorize::NO;
        };
        if caller_uid(conn, &sender).await == Some(0) {
            return authorize::YES;
        }
        match polkit_check(conn, &sender, action_id, false).await {
            Ok((authorized, challenge)) => {
                authorize_result(authorized, challenge)
            }
            Err(_) => authorize::NO
        }
    }

    /// Creates a transaction and returns its object path.
    ///
    /// The caller's unique bus name and uid are recorded on the transaction
    /// and reported through its `Sender` and `Uid` properties.
    #[zbus(name = "CreateTransaction")]
    async fn create_transaction(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let sender = header_sender(&header).unwrap_or_default();
        // `u32::MAX` is what PackageKit itself reports for an unknown uid;
        // reporting 0 would claim the transaction belongs to root.
        let uid = if sender.is_empty() {
            u32::MAX
        } else {
            caller_uid(conn, &sender).await.unwrap_or(u32::MAX)
        };

        let (path, state) = self
            .new_transaction_path()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        // `ObjectPath` borrows its backing string, so the source has to outlive
        // it. An owned `String` is kept alive by `path` for the rest of the fn.
        let object_path: ObjectPath<'_> =
            path.as_str().try_into().map_err(|_| {
                zbus::fdo::Error::Failed(format!(
                    "Internal error: invalid transaction object path: {path}"
                ))
            })?;

        if uid != u32::MAX
            && let Ok(mut state) = state.lock()
        {
            state.user = Some(zoi_core::invocation::user_name(uid));
        }
        let interface = PackageKitTransaction {
            state,
            transaction_path: Arc::new(Mutex::new(path.clone())),
            sender,
            uid
        };

        conn.object_server()
            .at(object_path.clone(), interface)
            .await
            // `at` reports whether the interface was newly added. A `false`
            // would mean the path was taken, which the monotonic counter
            // above already rules out, so the flag is not interesting here.
            .map(|_| ())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        Ok(OwnedObjectPath::from(object_path))
    }

    /// Returns object paths for transactions currently in progress.
    #[zbus(name = "GetTransactionList")]
    fn get_transaction_list(&self) -> Vec<OwnedObjectPath> {
        self.transaction_paths()
            .into_iter()
            .filter_map(|p| {
                let owned = p.clone();
                let path: ObjectPath<'_> = owned.as_str().try_into().ok()?;
                Some(OwnedObjectPath::from(path))
            })
            .collect()
    }

    /// Returns seconds since an action last completed successfully.
    ///
    /// Always zero. Zoi keeps its own audit log; a fabricated timestamp here
    /// would let a frontend schedule a refresh based on a lie.
    #[zbus(name = "GetTimeSinceAction")]
    fn get_time_since_action(&self, _role: u32) -> u32 {
        0
    }

    /// Signals that the backend state changed, so clients drop caches.
    #[zbus(name = "StateHasChanged")]
    fn state_has_changed(&self, reason: &str) {
        if reason == "posttrans" {
            self.emit_root("InstalledChanged");
        }
        self.emit_root("UpdatesChanged");
    }

    /// Suggests the daemon quit so a native tool can run unopposed.
    ///
    /// Accepted, and nothing needs doing: `zoid` holds no lock between
    /// transactions, so `zoi` in a terminal is not in its way. Anyone may
    /// call this, so it must not touch the transactions of others.
    #[zbus(name = "SuggestDaemonQuit")]
    fn suggest_daemon_quit(&self) {}

    /// Returns per-package history.
    ///
    /// Empty. The specification notes this only covers transactions done
    /// through `PackageKit`, and Zoi's own history lives in its audit log;
    /// reporting an empty list here is honest where inventing entries would
    /// not be.
    #[zbus(name = "GetPackageHistory")]
    fn get_package_history(
        &self,
        _names: Vec<String>,
        _count: u32
    ) -> HashMap<String, Vec<HashMap<String, OwnedVariant>>> {
        HashMap::new()
    }

    /// Returns daemon state for debugging.
    #[zbus(name = "GetDaemonState")]
    fn get_daemon_state(&self) -> String {
        format!(
            "backend={} version={} transactions={} network={}",
            BACKEND_NAME,
            env!("CARGO_PKG_VERSION"),
            self.transaction_paths().len(),
            network_state()
        )
    }

    /// Sets the daemon's proxy configuration.
    ///
    /// Accepted and ignored: Zoi reads proxy settings from the environment, so
    /// there is nothing to persist. Erroring would make a frontend report the
    /// backend as misconfigured.
    #[zbus(name = "SetProxy")]
    fn set_proxy(
        &self,
        _proxy_http: &str,
        _proxy_https: &str,
        _proxy_ftp: &str,
        _proxy_socks: &str,
        _no_proxy: &str,
        _pac: &str
    ) {
    }

    /// Emitted when a transaction is created or finishes.
    #[zbus(signal)]
    async fn transaction_list_changed(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        transactions: Vec<String>
    ) -> zbus::Result<()>;

    /// Emitted when a system restart has been scheduled.
    ///
    /// zbus requires zero-argument signals to take the emitter explicitly; the
    /// parameter is supplied by the generated dispatcher, never by a caller.
    #[zbus(signal)]
    async fn restart_schedule(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>
    ) -> zbus::Result<()>;

    /// Emitted when the installed package set may have changed.
    #[zbus(signal)]
    async fn installed_changed(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>
    ) -> zbus::Result<()>;

    /// Emitted when the repository list changed.
    #[zbus(signal)]
    async fn repo_list_changed(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>
    ) -> zbus::Result<()>;

    /// Emitted when the number of available updates changed.
    #[zbus(signal)]
    async fn updates_changed(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>
    ) -> zbus::Result<()>;
}

// ---------------------------------------------------------------------------
// Transaction object: org.freedesktop.PackageKit.Transaction
// ---------------------------------------------------------------------------

/// One transaction.
///
/// All methods return immediately; results arrive as signals.
struct PackageKitTransaction {
    /// Mutable transaction state.
    state: Arc<Mutex<TransactionState>>,
    /// The object path this interface is served at.
    ///
    /// Held explicitly because signals are emitted from worker threads that
    /// only hold a `Reporter`, and zbus gives an interface body no access
    /// to its own object path.
    transaction_path: Arc<Mutex<String>>,
    /// D-Bus name of the creator, reported as `Sender`.
    sender: String,
    /// Uid of the creator.
    uid: u32
}

impl PackageKitTransaction {
    /// Builds a reporter for this transaction.
    fn reporter(&self) -> Reporter {
        // The object path is needed to emit signals, and zbus does not expose
        // it to an interface method's body. It is reconstructed from
        // the object's registered path instead, which the daemon
        // records when the transaction is created.
        let path: String = self
            .transaction_path
            .lock()
            .map(|p| p.clone())
            .unwrap_or_default();
        Reporter::new(&path, self.state.clone())
    }

    /// Takes this transaction for `role`, on behalf of `caller`.
    ///
    /// # Errors
    ///
    /// Returns a D-Bus error for anyone but the client that created the
    /// transaction, and when it was used already.
    fn claim_for(
        &self,
        caller: Option<&str>,
        role: u32
    ) -> zbus::fdo::Result<()> {
        check_owner(&self.sender, caller)?;
        if self.reporter().change(|state| state.claim(role)) == Some(true) {
            return Ok(());
        }
        Err(zbus::fdo::Error::Failed(
            "This transaction has been used; create another one".to_string()
        ))
    }

    /// Takes this transaction for `role`, on behalf of the caller in
    /// `header` (see [`Self::claim_for`]).
    fn claim(
        &self,
        role: u32,
        header: &zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.claim_for(header_sender(header).as_deref(), role)
    }

    /// Takes this transaction for `role` and spawns `work` for it.
    fn start<F>(
        &self,
        role: u32,
        header: &zbus::message::Header<'_>,
        work: F
    ) -> zbus::fdo::Result<()>
    where
        F: FnOnce(&Reporter) -> Result<()> + Send + 'static
    {
        self.claim(role, header)?;
        spawn(&self.reporter(), work);
        Ok(())
    }

    /// Answers a request for something Zoi does not do over D-Bus.
    ///
    /// # Errors
    ///
    /// Returns the answer: this is always an error (see [`Self::turn_down`]).
    fn refuse(
        &self,
        role: u32,
        header: &zbus::message::Header<'_>,
        message: &str
    ) -> zbus::fdo::Result<()> {
        self.claim(role, header)?;
        Err(self.turn_down(error_code::NOT_SUPPORTED, message))
    }

    /// Fails the transaction before it began, and returns the error that is
    /// the answer to the call.
    ///
    /// Clients made with `PackageKit`'s library wait for `Finished` only once
    /// the call is answered. They would miss the one sent here and wait for
    /// good, if the answer was not an error.
    fn turn_down(&self, code: u32, message: &str) -> zbus::fdo::Error {
        self.reporter().fail(code, message.to_string());
        let message = message.to_string();
        match code {
            error_code::NOT_SUPPORTED => {
                zbus::fdo::Error::NotSupported(message)
            }
            error_code::TRANSACTION_ERROR => zbus::fdo::Error::Failed(message),
            _ => zbus::fdo::Error::InvalidArgs(message)
        }
    }

    /// Fails the transaction in a booted snapshot, also one that only looks
    /// at what would change: the desktop then says why before it asks for
    /// anything.
    ///
    /// # Errors
    ///
    /// Returns the answer to the call then.
    fn accept_system(&self) -> zbus::fdo::Result<()> {
        zoi_system::snapshot::refuse_in_snapshot().map_err(|e| {
            self.turn_down(error_code::TRANSACTION_ERROR, &format!("{e:#}."))
        })
    }

    /// Fails the transaction with `PACKAGE_ID_INVALID` when one of `sources`,
    /// made from the ids a client sent, is not a registry's package (see
    /// [`is_registry_source`]).
    ///
    /// # Errors
    ///
    /// Returns the answer to the call then.
    fn accept_sources(&self, sources: &[String]) -> zbus::fdo::Result<()> {
        let Some(bad) = sources.iter().find(|s| !is_registry_source(s)) else {
            return Ok(());
        };
        Err(self.turn_down(
            error_code::PACKAGE_ID_INVALID,
            &format!(
                "'{bad}' is not a package of a registry. Files are installed \
                 with InstallFiles or 'zoi install'."
            )
        ))
    }

    /// Records the caller's transaction flags (the `TransactionFlags`
    /// property), and fails the transaction with `NOT_SUPPORTED` when they
    /// ask for something Zoi cannot do.
    ///
    /// # Errors
    ///
    /// Returns the answer to the call then.
    fn accept_flags(&self, flags: u64) -> zbus::fdo::Result<()> {
        if let Ok(mut state) = self.state.lock() {
            state.transaction_flags = flags;
        }
        unsupported_flags(flags).map_or(Ok(()), |message| {
            Err(self.turn_down(error_code::NOT_SUPPORTED, &message))
        })
    }

    /// Prepares an offline update of `package_ids` (every update when
    /// empty): `UpdatePackages` or `UpgradeSystem` with `ONLY_DOWNLOAD`
    /// (see [`do_prepare_offline`]).
    fn prepare_offline(
        &self,
        flags: u64,
        package_ids: Vec<String>,
        header: &zbus::message::Header<'_>
    ) {
        if let Ok(mut state) = self.state.lock() {
            state.transaction_flags = flags;
        }
        self.start_authorized(
            header_sender(header),
            action::SYSTEM_UPDATE,
            move |r| do_prepare_offline(&package_ids, r)
        );
    }

    /// Spawns mutating work that first has to be authorized.
    ///
    /// Authorization runs on the worker thread rather than in the D-Bus
    /// method: an interactive polkit check lasts as long as the user takes to
    /// type a password, and the method has to return immediately. Until it
    /// succeeds nothing is touched; a denial finishes the transaction with
    /// `NOT_AUTHORIZED`. The transaction must have been taken
    /// ([`Self::claim`]).
    fn start_authorized<F>(
        &self,
        sender: Option<String>,
        action_id: &'static str,
        work: F
    ) where
        F: FnOnce(&Reporter) -> Result<()> + Send + 'static
    {
        let mut interactive = true;
        if let Ok(mut state) = self.state.lock() {
            state.mutating = true;
            interactive = allows_interaction(&state.hints);
        }
        spawn(&self.reporter(), move |r| {
            r.set_status(status::WAITING_FOR_AUTH);
            let conn = dbus_connection()?;
            async_io::block_on(authorize_sender(
                &conn,
                sender.as_deref(),
                action_id,
                interactive
            ))?;
            r.set_status(status::RUNNING);
            work(r)
        });
    }
}

/// Properties and methods on a transaction object.
#[zbus::interface(name = "org.freedesktop.PackageKit.Transaction")]
impl PackageKitTransaction {
    // --- properties ---

    /// What this transaction was asked to do.
    #[zbus(property)]
    fn role(&self) -> u32 {
        self.state.lock().map_or(role::UNKNOWN, |s| s.role)
    }

    /// Current status.
    #[zbus(property)]
    fn status(&self) -> u32 {
        self.state.lock().map_or(status::UNKNOWN, |s| s.status)
    }

    /// Last package id processed.
    #[zbus(property)]
    fn last_package(&self) -> String {
        self.state
            .lock()
            .map(|s| s.last_package.clone())
            .unwrap_or_default()
    }

    /// Uid of the user that started the transaction.
    #[zbus(property)]
    fn uid(&self) -> u32 {
        self.uid
    }

    /// D-Bus name of the process that started the transaction.
    #[zbus(property)]
    fn sender(&self) -> String {
        self.sender.clone()
    }

    /// Completion percentage; 101 when not calculable.
    #[zbus(property)]
    fn percentage(&self) -> u32 {
        self.state.lock().map_or(101, |s| s.percentage)
    }

    /// Whether the transaction can be cancelled.
    ///
    /// False once every package is in place and only hooks and boot files are
    /// left, and while a change is undone: `zoi` finishes that.
    #[zbus(property)]
    fn allow_cancel(&self) -> bool {
        self.state.lock().is_ok_and(|s| s.can_cancel())
    }

    /// Whether the original caller is still connected.
    #[zbus(property)]
    fn caller_active(&self) -> bool {
        true
    }

    /// Seconds elapsed.
    #[zbus(property)]
    fn elapsed_time(&self) -> u32 {
        self.state
            .lock()
            .map_or(0, |s| s.started.elapsed().as_secs() as u32)
    }

    /// Seconds remaining, or zero when unknown.
    #[zbus(property)]
    fn remaining_time(&self) -> u32 {
        0
    }

    /// Bytes per second, or zero when unknown.
    #[zbus(property)]
    fn speed(&self) -> u32 {
        0
    }

    /// Bytes still to download.
    #[zbus(property)]
    fn download_size_remaining(&self) -> u64 {
        0
    }

    /// Transaction flags as set by the caller.
    #[zbus(property)]
    fn transaction_flags(&self) -> u64 {
        self.state.lock().map_or(0, |s| s.transaction_flags)
    }

    // --- hints and control ---

    /// Sets transaction hints such as `locale` or `interactive`.
    ///
    /// `interactive=false` keeps polkit from asking the user for a password:
    /// what needs one is refused then. The others are ignored; `zoi` itself
    /// always runs with `--yes`, as there is no terminal to answer on.
    #[zbus(name = "SetHints")]
    fn set_hints(
        &self,
        hints: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        check_owner(&self.sender, header_sender(&header).as_deref())?;
        if let Ok(mut state) = self.state.lock() {
            state.hints = hints;
        }
        Ok(())
    }

    /// Records acceptance of an end-user licence agreement.
    ///
    /// Zoi package definitions carry an SPDX licence expression, not a
    /// clickable EULA, so there is nothing to record.
    #[zbus(name = "AcceptEula")]
    fn accept_eula(
        &self,
        _eula_id: &str,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        check_owner(&self.sender, header_sender(&header).as_deref())
    }

    /// Requests cancellation.
    ///
    /// Before `zoi` runs, the transaction finishes as cancelled without
    /// running it. While it runs, it is asked to stop: it ends at once while
    /// it resolves and downloads, and undoes what it did once it changes
    /// packages. When every package is in place it finishes instead: the
    /// request is refused with `CannotCancel` (and `AllowCancel` is false).
    /// The transaction reports what really happened, also when the request
    /// came too late. Only its creator and root may cancel a transaction.
    #[zbus(name = "Cancel")]
    async fn cancel(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection
    ) -> zbus::fdo::Result<()> {
        let caller = header_sender(&header);
        let is_root = match &caller {
            Some(caller) if *caller != self.sender => {
                caller_uid(conn, caller).await == Some(0)
            }
            _ => false
        };
        if !is_root {
            check_owner(&self.sender, caller.as_deref())?;
        }
        let accepted = self.reporter().change(TransactionState::cancel);
        if accepted != Some(true) {
            return Err(zbus::fdo::Error::Failed(format!(
                "CannotCancel (error {}): the transaction is finishing or has \
                 finished",
                error_code::CANNOT_CANCEL
            )));
        }
        Ok(())
    }

    // --- queries ---

    /// Lists packages, honouring the filter bitfield.
    #[zbus(name = "GetPackages")]
    fn get_packages(
        &self,
        filter: u64,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_PACKAGES, &header, move |r| {
            do_get_packages(filter, r)
        })
    }

    /// Searches package names.
    #[zbus(name = "SearchNames")]
    fn search_names(
        &self,
        filter: u64,
        values: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::SEARCH_NAME, &header, move |r| {
            do_search(&values, false, filter, r)
        })
    }

    /// Searches package names, summaries, licences and URLs.
    #[zbus(name = "SearchDetails")]
    fn search_details(
        &self,
        filter: u64,
        values: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::SEARCH_DETAILS, &header, move |r| {
            do_search(&values, true, filter, r)
        })
    }

    /// Resolves names to package ids.
    #[zbus(name = "Resolve")]
    fn resolve(
        &self,
        filter: u64,
        packages: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::RESOLVE, &header, move |r| {
            do_resolve(&packages, filter, r)
        })
    }

    /// Returns details for specific packages.
    #[zbus(name = "GetDetails")]
    fn get_details(
        &self,
        package_ids: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_DETAILS, &header, move |r| {
            do_get_details(&package_ids, r)
        })
    }

    /// Returns the file list for specific packages.
    #[zbus(name = "GetFiles")]
    fn get_files(
        &self,
        package_ids: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_FILES, &header, move |r| {
            do_get_files(&package_ids, r)
        })
    }

    /// Lists installed packages with available updates.
    #[zbus(name = "GetUpdates")]
    fn get_updates(
        &self,
        filter: u64,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_UPDATES, &header, move |r| {
            do_get_updates(filter, r)
        })
    }

    /// Returns details of specific updates.
    ///
    /// The answer is one `UpdateDetails` signal: the security advisories an
    /// update fixes, whether it needs a restart, and the homepage. Zoi's
    /// registries publish no changelogs.
    #[zbus(name = "GetUpdateDetail")]
    fn get_update_detail(
        &self,
        package_ids: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_UPDATE_DETAIL, &header, move |r| {
            do_get_update_detail(&package_ids, r)
        })
    }

    /// Lists distribution upgrades. Always empty for a rolling distribution.
    #[zbus(name = "GetDistroUpgrades")]
    fn get_distro_upgrades(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_DISTRO_UPGRADES, &header, do_get_distro_upgrades)
    }

    /// Lists configured repositories.
    #[zbus(name = "GetRepoList")]
    fn get_repo_list(
        &self,
        _filter: u64,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_REPO_LIST, &header, |r| {
            do_repo_list(r);
            Ok(())
        })
    }

    /// Returns packages a package depends on.
    ///
    /// Emits the package itself plus its declared dependencies. Zoi resolves
    /// the full closure during install and reports it then, so pre-flight
    /// enumeration here would be duplicated work.
    #[zbus(name = "DependsOn")]
    fn depends_on(
        &self,
        filter: u64,
        package_ids: Vec<String>,
        _recursive: bool,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::DEPENDS_ON, &header, move |r| {
            r.set_status(status::QUERY);
            let installed = zoi_resolver::local::get_installed_packages()
                .unwrap_or_default();
            let mut entries = Vec::new();

            for raw in &package_ids {
                let wanted = PkId::parse(raw);
                if let Some(manifest) =
                    installed.iter().find(|m| wanted.matches(m))
                {
                    for dep in &manifest.installed_dependencies {
                        let Some(dep_name) = dependency_name(dep) else {
                            continue;
                        };
                        if let Some(dep_manifest) =
                            installed.iter().find(|m| m.name == dep_name)
                            && filter_allows(filter, true)
                        {
                            entries.push(installed_entry(dep_manifest));
                        }
                    }
                }
            }

            r.packages(entries);
            Ok(())
        })
    }

    /// Returns packages that depend on a package.
    #[zbus(name = "RequiredBy")]
    fn required_by(
        &self,
        filter: u64,
        package_ids: Vec<String>,
        _recursive: bool,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::REQUIRED_BY, &header, move |r| {
            r.set_status(status::QUERY);
            let installed = zoi_resolver::local::get_installed_packages()
                .unwrap_or_default();
            let mut entries = Vec::new();

            for raw in &package_ids {
                let wanted = PkId::parse(raw);
                if !filter_allows(filter, true) {
                    continue;
                }
                for manifest in &installed {
                    if depends_on_name(manifest, &wanted.name) {
                        entries.push(installed_entry(manifest));
                    }
                }
            }

            r.packages(entries);
            Ok(())
        })
    }

    /// Finds packages providing a file or command.
    #[zbus(name = "WhatProvides")]
    fn what_provides(
        &self,
        filter: u64,
        values: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::WHAT_PROVIDES, &header, move |r| {
            r.set_status(status::QUERY);
            // Only installed packages record what they provide.
            let installed = if filter_allows(filter, true) {
                zoi_resolver::local::get_installed_packages()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut entries = Vec::new();

            for wanted in &values {
                let wanted = wanted.trim_start_matches('/');
                for manifest in &installed {
                    // `bins` is the authoritative list of what a package puts
                    // on PATH, so it answers "which package
                    // provides this command"
                    // far more reliably than scanning the whole file list.
                    if manifest
                        .bins
                        .as_ref()
                        .is_some_and(|bins| bins.iter().any(|b| b == wanted))
                    {
                        entries.push(installed_entry(manifest));
                    }
                }
            }

            r.packages(entries);
            Ok(())
        })
    }

    /// Returns old transaction records. Zoi keeps its own transaction log
    /// (`zoi transaction list`), not `PackageKit`'s, so the answer is empty:
    /// no `Transaction` signal, then `Finished`.
    #[zbus(name = "GetOldTransactions")]
    fn get_old_transactions(
        &self,
        _number: u32,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.start(role::GET_OLD_TRANSACTIONS, &header, |r| {
            r.set_status(status::QUERY);
            Ok(())
        })
    }

    // --- mutations ---

    /// Re-downloads repository metadata. `force` makes no difference (see
    /// [`do_refresh_cache`]).
    #[zbus(name = "RefreshCache")]
    fn refresh_cache(
        &self,
        _force: bool,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.claim(role::REFRESH_CACHE, &header)?;
        self.start_authorized(
            header_sender(&header),
            action::SYSTEM_SOURCES_REFRESH,
            move |r| {
                // The root signal is what makes a running frontend's update
                // badge refresh. It is emitted either way, because "there are
                // no updates" is itself information a frontend needs.
                let outcome = do_refresh_cache(r);
                r.announce("UpdatesChanged");
                outcome
            }
        );
        Ok(())
    }

    /// Installs packages.
    #[zbus(name = "InstallPackages")]
    fn install_packages(
        &self,
        transaction_flags: u64,
        package_ids: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.claim(role::INSTALL_PACKAGES, &header)?;
        self.accept_system()?;
        self.accept_flags(transaction_flags)?;
        // The version and repository a full id names are kept, so the
        // package the client picked is the one installed.
        let packages = install_sources(&package_ids);
        self.accept_sources(&packages)?;
        if transaction_flags & transaction_flag::SIMULATE != 0 {
            spawn(&self.reporter(), move |r| simulate_install(&packages, r));
            return Ok(());
        }
        self.start_authorized(
            header_sender(&header),
            action::PACKAGE_INSTALL,
            move |r| do_install(&packages, &package_ids, r)
        );
        Ok(())
    }

    /// Removes packages.
    #[zbus(name = "RemovePackages")]
    fn remove_packages(
        &self,
        transaction_flags: u64,
        package_ids: Vec<String>,
        allow_deps: bool,
        autoremove: bool,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.claim(role::REMOVE_PACKAGES, &header)?;
        self.accept_system()?;
        self.accept_flags(transaction_flags)?;
        if transaction_flags & transaction_flag::SIMULATE != 0 {
            spawn(&self.reporter(), move |r| {
                r.set_status(status::DEP_RESOLVE);
                let plan = removal_plan(&package_ids, allow_deps)?;
                r.packages(plan.iter().map(removing_entry).collect());
                Ok(())
            });
            return Ok(());
        }
        self.start_authorized(
            header_sender(&header),
            action::PACKAGE_REMOVE,
            move |r| do_remove(&package_ids, allow_deps, autoremove, r)
        );
        Ok(())
    }

    /// Updates packages, or all of them when the list is empty.
    #[zbus(name = "UpdatePackages")]
    fn update_packages(
        &self,
        transaction_flags: u64,
        package_ids: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.claim(role::UPDATE_PACKAGES, &header)?;
        self.accept_system()?;
        // An update moves to the newest build, so only the name and
        // repository of an id matter.
        let packages = update_sources(&package_ids);
        self.accept_sources(&packages)?;
        if transaction_flags & transaction_flag::SIMULATE == 0
            && transaction_flags & transaction_flag::ONLY_DOWNLOAD != 0
        {
            self.prepare_offline(transaction_flags, package_ids, &header);
            return Ok(());
        }
        self.accept_flags(transaction_flags)?;
        if transaction_flags & transaction_flag::SIMULATE != 0 {
            spawn(&self.reporter(), move |r| simulate_update(&package_ids, r));
            return Ok(());
        }
        self.start_authorized(
            header_sender(&header),
            action::SYSTEM_UPDATE,
            move |r| do_update(&packages, &package_ids, r)
        );
        Ok(())
    }

    /// Downloads packages without installing them.
    ///
    /// Zoi's transaction model has no separate download step: archives are
    /// fetched, verified and committed as one atomic operation. Reported as
    /// unsupported rather than silently converted into an install, because a
    /// frontend offering "Download" expects nothing to be installed.
    #[zbus(name = "DownloadPackages")]
    fn download_packages(
        &self,
        _store_in_cache: bool,
        _package_ids: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::DOWNLOAD_PACKAGES,
            &header,
            "Zoi has no separate download step; archives are fetched and \
             installed in one transaction."
        )
    }

    /// Installs packages from local files.
    ///
    /// Delegated to `zoi install <path>`, which is how Zoi consumes a `.zpa`
    /// archive. A frontend's MIME filter will not offer `.zpa` files, so this
    /// exists mainly for direct API users.
    #[zbus(name = "InstallFiles")]
    fn install_files(
        &self,
        transaction_flags: u64,
        full_paths: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.claim(role::INSTALL_FILES, &header)?;
        self.accept_system()?;
        self.accept_flags(transaction_flags)?;
        if transaction_flags & transaction_flag::SIMULATE != 0 {
            spawn(&self.reporter(), move |r| {
                validate_file_paths(&full_paths)?;
                r.packages(
                    full_paths
                        .iter()
                        .map(|p| (info::INSTALLING, p.clone(), String::new()))
                        .collect()
                );
                Ok(())
            });
            return Ok(());
        }
        // Local files bypass repository signatures, so they need the
        // stronger "untrusted" action, exactly as upstream PackageKit does.
        self.start_authorized(
            header_sender(&header),
            action::PACKAGE_INSTALL_UNTRUSTED,
            move |r| do_install_files(&full_paths, r)
        );
        Ok(())
    }

    /// Performs a distribution upgrade.
    ///
    /// Delegated to `zoi update --all`, which is the upgrade path for a rolling
    /// or registry-managed `ZoiOS` distribution.
    #[zbus(name = "UpgradeSystem")]
    fn upgrade_system(
        &self,
        transaction_flags: u64,
        _distro_id: &str,
        _upgrade_kind: u32,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.claim(role::UPGRADE_SYSTEM, &header)?;
        self.accept_system()?;
        if transaction_flags & transaction_flag::SIMULATE == 0
            && transaction_flags & transaction_flag::ONLY_DOWNLOAD != 0
        {
            self.prepare_offline(transaction_flags, Vec::new(), &header);
            return Ok(());
        }
        self.accept_flags(transaction_flags)?;
        if transaction_flags & transaction_flag::SIMULATE != 0 {
            spawn(&self.reporter(), |r| simulate_update(&[], r));
            return Ok(());
        }
        self.start_authorized(
            header_sender(&header),
            action::SYSTEM_UPDATE,
            move |r| do_update(&[], &[], r)
        );
        Ok(())
    }

    /// Enables or disables a repository.
    #[zbus(name = "RepoEnable")]
    fn repo_enable(
        &self,
        _repo_id: &str,
        _enabled: bool,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::REPO_ENABLE,
            &header,
            "Repositories are configured with 'zoi sync add' and 'zoi repo', \
             not over D-Bus."
        )
    }

    /// Sets a backend-specific repository parameter.
    #[zbus(name = "RepoSetData")]
    fn repo_set_data(
        &self,
        _repo_id: &str,
        _parameter: &str,
        _value: &str,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::REPO_SET_DATA,
            &header,
            "Repository data is set in repo.yaml, not over D-Bus."
        )
    }

    /// Removes a repository.
    #[zbus(name = "RepoRemove")]
    fn repo_remove(
        &self,
        _transaction_flags: u64,
        _repo_id: &str,
        _autoremove: bool,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::REPO_REMOVE,
            &header,
            "Repositories are managed with 'zoi repo remove'."
        )
    }

    /// Installs a signing key.
    #[zbus(name = "InstallSignature")]
    fn install_signature(
        &self,
        _sig_type: u32,
        _key_id: &str,
        _package_id: &str,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::INSTALL_SIGNATURE,
            &header,
            "Signing keys are managed with 'zoi pgp import'."
        )
    }

    /// Searches the files of packages.
    #[zbus(name = "SearchFiles")]
    fn search_files(
        &self,
        _filter: u64,
        _values: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::SEARCH_FILE,
            &header,
            "Files of packages are found with 'zoi provides'."
        )
    }

    /// Lists the packages of a group.
    #[zbus(name = "SearchGroups")]
    fn search_groups(
        &self,
        _filter: u64,
        _values: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::SEARCH_GROUP,
            &header,
            "The packages of Zoi have no groups."
        )
    }

    /// Lists the categories of packages.
    #[zbus(name = "GetCategories")]
    fn get_categories(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::GET_CATEGORIES,
            &header,
            "The packages of Zoi have no categories."
        )
    }

    /// Repairs what is installed.
    #[zbus(name = "RepairSystem")]
    fn repair_system(
        &self,
        _transaction_flags: u64,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::REPAIR_SYSTEM,
            &header,
            "What is installed is checked with 'zoi doctor'."
        )
    }

    /// Tells about package files.
    #[zbus(name = "GetDetailsLocal")]
    fn get_details_local(
        &self,
        _files: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::GET_DETAILS_LOCAL,
            &header,
            "Package files are read with 'zoi package info'."
        )
    }

    /// Lists what package files install.
    #[zbus(name = "GetFilesLocal")]
    fn get_files_local(
        &self,
        _files: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>
    ) -> zbus::fdo::Result<()> {
        self.refuse(
            role::GET_FILES_LOCAL,
            &header,
            "Package files are read with 'zoi package info'."
        )
    }

    // --- signals ---

    /// Emits package results.
    ///
    /// The specification defines this as `a(uss)`: an array of
    /// `(info, package_id, summary)` tuples.
    #[zbus(signal)]
    async fn packages(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        packages: Vec<(u32, String, String)>
    ) -> zbus::Result<()>;

    /// Emits details for one package.
    #[zbus(signal)]
    async fn details(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        data: HashMap<String, OwnedVariant>
    ) -> zbus::Result<()>;

    /// Emits the file list for one package.
    #[zbus(signal)]
    async fn files(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        package_id: String,
        file_list: Vec<String>
    ) -> zbus::Result<()>;

    /// Emits information about one repository.
    #[zbus(signal)]
    async fn repo_detail(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        repo_id: String,
        description: String,
        enabled: bool
    ) -> zbus::Result<()>;

    /// Emits progress for a single package.
    #[zbus(signal)]
    async fn item_progress(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        id: String,
        status: u32,
        percentage: u32
    ) -> zbus::Result<()>;

    /// Emits a restart requirement.
    #[zbus(signal)]
    async fn require_restart(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        type_: u32,
        package_id: String
    ) -> zbus::Result<()>;

    /// Emits a fatal error.
    #[zbus(signal)]
    async fn error_code(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        code: u32,
        details: String
    ) -> zbus::Result<()>;

    /// Signals that the transaction has finished.
    #[zbus(signal)]
    async fn finished(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        exit: u32,
        runtime: u32
    ) -> zbus::Result<()>;

    /// Emits a distribution upgrade record.
    #[zbus(signal)]
    async fn distro_upgrade(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        type_: u32,
        name: String,
        summary: String
    ) -> zbus::Result<()>;

    /// Emits a summary record for a past transaction.
    #[zbus(signal)]
    async fn transaction(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        object_path: OwnedObjectPath,
        timespec: String,
        succeeded: bool,
        role: u32,
        duration: u32,
        data: String,
        uid: u32,
        cmdline: String
    ) -> zbus::Result<()>;

    /// Emits an update-details record.
    #[zbus(signal)]
    async fn update_details(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        details: Vec<UpdateDetail>
    ) -> zbus::Result<()>;

    /// Emits a request to show an EULA.
    #[zbus(signal)]
    async fn eula_required(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>,
        eula_id: String,
        package_id: String,
        vendor_name: String,
        license_agreement: String
    ) -> zbus::Result<()>;

    /// Signals that the client may destroy the transaction object.
    #[zbus(signal)]
    async fn destroy(
        &self,
        _emitter: &zbus::object_server::SignalEmitter<'_>
    ) -> zbus::Result<()>;
}

// ---------------------------------------------------------------------------
// Offline updates: org.freedesktop.PackageKit.Offline at
// /org/freedesktop/PackageKit
// ---------------------------------------------------------------------------

/// The offline update interface (see [`zoi_system::offline`]): what GNOME
/// Software and Discover use to install updates at the next boot.
///
/// Its state lives in files, not here: `zoid offline-update` (at that boot)
/// and frontends (watching `prepared-update`, reading the results) share
/// them.
struct PackageKitOffline;

/// The root of the running system, whose offline update this is.
fn system_root_path() -> &'static std::path::Path {
    std::path::Path::new("/")
}

/// A D-Bus error for an offline update request that failed.
fn offline_error(e: &anyhow::Error) -> zbus::fdo::Error {
    match e.downcast_ref::<PkError>() {
        Some(p) if p.code == error_code::NOT_AUTHORIZED => {
            zbus::fdo::Error::AccessDenied(p.message.clone())
        }
        _ => zbus::fdo::Error::Failed(format!("{e:#}"))
    }
}

/// Emits `PropertiesChanged` for the offline update interface, from a
/// worker thread (never from inside a D-Bus method, see the module docs).
fn offline_changed() {
    let Ok(conn) = dbus_connection() else {
        return;
    };
    let _ = async_io::block_on(async {
        let iface = conn
            .object_server()
            .interface::<_, PackageKitOffline>(ROOT_PATH)
            .await?;
        let emitter = iface.signal_emitter();
        let offline = iface.get().await;
        offline.update_prepared_changed(emitter).await?;
        offline.update_triggered_changed(emitter).await?;
        offline.trigger_action_changed(emitter).await?;
        Ok::<(), zbus::Error>(())
    });
}

/// D-Bus properties and methods of the offline update interface.
#[zbus::interface(name = "org.freedesktop.PackageKit.Offline")]
impl PackageKitOffline {
    /// Whether an update is prepared (downloaded, ready to trigger).
    #[zbus(property)]
    fn update_prepared(&self) -> bool {
        zoi_system::offline::is_prepared(system_root_path())
    }

    /// Whether the next boot installs the prepared update.
    #[zbus(property)]
    fn update_triggered(&self) -> bool {
        zoi_system::offline::is_triggered(system_root_path())
    }

    /// Whether a distribution upgrade is prepared: never, a rolling
    /// `ZoiOS` has none.
    #[zbus(property)]
    fn upgrade_prepared(&self) -> bool {
        false
    }

    /// Whether a distribution upgrade is triggered: never.
    #[zbus(property)]
    fn upgrade_triggered(&self) -> bool {
        false
    }

    /// The prepared distribution upgrade (`name`, `version`): none.
    #[zbus(property)]
    fn prepared_upgrade(&self) -> HashMap<String, OwnedVariant> {
        HashMap::new()
    }

    /// What happens after the triggered update: `reboot`, `power-off`, or
    /// `unset` when nothing is triggered.
    #[zbus(property)]
    fn trigger_action(&self) -> String {
        zoi_system::offline::trigger_action(system_root_path())
            .map_or("unset", zoi_system::offline::Action::as_str)
            .to_string()
    }

    /// Makes the next boot install the prepared update, then `action`
    /// (`reboot` or `power-off`). The caller reboots.
    #[zbus(name = "Trigger")]
    async fn trigger(
        &self,
        action: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>
    ) -> zbus::fdo::Result<()> {
        let action = zoi_system::offline::Action::parse(action)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
        zoi_system::snapshot::refuse_in_snapshot()
            .map_err(|e| offline_error(&e))?;
        let sender = header_sender(&header);
        authorize_sender(
            conn,
            sender.as_deref(),
            action::TRIGGER_OFFLINE_UPDATE,
            true
        )
        .await
        .map_err(|e| offline_error(&e))?;
        zoi_system::offline::trigger(system_root_path(), action)
            .map_err(|e| offline_error(&e))?;
        let _ = self.update_triggered_changed(&emitter).await;
        let _ = self.trigger_action_changed(&emitter).await;
        Ok(())
    }

    /// Triggers a distribution upgrade: not supported, a rolling `ZoiOS`
    /// is upgraded by its updates.
    #[zbus(name = "TriggerUpgrade")]
    fn trigger_upgrade(&self, _action: &str) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported(
            "ZoiOS is a rolling distribution: it has no upgrades to prepare, \
             only updates"
                .to_string()
        ))
    }

    /// Stops the next boot from installing the prepared update, which stays
    /// prepared.
    #[zbus(name = "Cancel")]
    async fn cancel(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>
    ) -> zbus::fdo::Result<()> {
        let sender = header_sender(&header);
        authorize_sender(
            conn,
            sender.as_deref(),
            action::TRIGGER_OFFLINE_UPDATE,
            true
        )
        .await
        .map_err(|e| offline_error(&e))?;
        zoi_system::offline::cancel(system_root_path())
            .map_err(|e| offline_error(&e))?;
        let _ = self.update_triggered_changed(&emitter).await;
        let _ = self.trigger_action_changed(&emitter).await;
        Ok(())
    }

    /// Forgets the results of the last offline update (after a frontend
    /// showed them).
    #[zbus(name = "ClearResults")]
    async fn clear_results(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection
    ) -> zbus::fdo::Result<()> {
        let sender = header_sender(&header);
        authorize_sender(
            conn,
            sender.as_deref(),
            action::CLEAR_OFFLINE_UPDATE,
            true
        )
        .await
        .map_err(|e| offline_error(&e))?;
        zoi_system::offline::clear_results(system_root_path())
            .map_err(|e| offline_error(&e))
    }

    /// The `PackageKit` ids of the prepared update.
    #[zbus(name = "GetPrepared")]
    fn get_prepared(&self) -> zbus::fdo::Result<Vec<String>> {
        let ids = zoi_system::offline::prepared_ids(system_root_path());
        if ids.is_empty() {
            return Err(zbus::fdo::Error::FileNotFound(
                "No offline updates have been prepared".to_string()
            ));
        }
        Ok(ids)
    }
}

// ---------------------------------------------------------------------------
// Service wiring
// ---------------------------------------------------------------------------

/// Global connection handle.
///
/// Signals are emitted from worker threads, which need access to the
/// connection. A `OnceLock` holds it because there is exactly one system-bus
/// connection per process and it must outlive every transaction.
static CONNECTION: std::sync::OnceLock<Connection> = std::sync::OnceLock::new();

/// Returns the shared system-bus connection.
pub(crate) fn dbus_connection() -> Result<Connection> {
    CONNECTION
        .get()
        .cloned()
        .context("The PackageKit D-Bus service is not running")
}

/// Starts the `PackageKit` service on the system bus.
///
/// zbus 6 has no blocking connection, so the connection is built on a dedicated
/// thread that then parks inside the executor for the rest of the process.
///
/// Parking is the important part. The connection's own runtime drives its
/// D-Bus I/O, but the executor that established that runtime has to stay alive
/// for as long as the connection does: letting the thread fall out of
/// `block_on` tears the runtime down, and dropping the connection takes the
/// `PackageKit` bus name with it. `main` spends its life blocked on the Unix
/// socket accept loop, so it cannot be the thread that hosts this.
///
/// # Errors
///
/// Returns an error if the hosting thread cannot be spawned. A failure to reach
/// the bus is reported on that thread rather than here, because by the time it
/// could be returned the caller has already moved on to its accept loop.
pub(crate) fn start_packagekit() -> Result<()> {
    std::thread::Builder::new()
        .name("zoi-dbus".to_string())
        .spawn(|| {
            let result = async_io::block_on(async {
                let conn = zbus::connection::Builder::system()
                    .name(BUS_NAME)
                    .serve_at(ROOT_PATH, PackageKitRoot::new())
                    .serve_at(ROOT_PATH, PackageKitOffline)
                    .build()
                    .await
                    .context(
                        "Failed to connect to the system D-Bus, request the \
                         PackageKit bus name, or export the root interface"
                    )?;

                // Stored before use so worker threads can reach it.
                CONNECTION.set(conn).ok();

                println!(
                    "{} PackageKit service ready on {BUS_NAME} ({ROOT_PATH})",
                    "::".bold().blue()
                );

                // Never resolves. The connection must outlive this future, and
                // dropping it would release the bus name.
                std::future::pending::<()>().await;
                #[allow(unreachable_code)]
                Ok::<(), anyhow::Error>(())
            });

            if let Err(e) = result {
                eprintln!(
                    "Warning: failed to start the PackageKit interface: \
                     {e:#}. Desktop package tools will not work; the zoi CLI \
                     is unaffected."
                );
            }
        })
        .context("Failed to spawn the D-Bus thread")?;

    Ok(())
}

#[cfg(test)]
mod bus_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Recovers the `PkErrorEnum` code carried by an error.
    fn pk_code(e: &anyhow::Error) -> Option<u32> {
        e.downcast_ref::<PkError>().map(|p| p.code)
    }

    #[test]
    fn being_offline_is_told_as_no_network() {
        assert_eq!(failure_code(Code::Offline), Some(error_code::NO_NETWORK));
    }

    /// Desktops name every update rather than none.
    #[test]
    fn naming_every_update_updates_everything() {
        let update = |info, id: &str| (info, id.to_string(), String::new());
        let updates = [
            update(info::NORMAL, "vim;9.1;amd64;core"),
            update(info::SECURITY, "git;2.50;amd64;core"),
            update(info::BLOCKED, "zsh;5.9;amd64;core")
        ];
        let vim = "vim;9.1;amd64;core".to_string();
        let git = "git;2.50;amd64;core".to_string();
        assert!(names_every_update(&[], &updates));
        assert!(names_every_update(&[git, vim.clone()], &updates));
        assert!(!names_every_update(&[vim], &updates));
    }

    /// A sync may end between copying the registries and reading them.
    #[test]
    fn what_is_read_is_what_was_copied() {
        use std::cell::Cell;

        for syncs in 0..4 {
            let live = Cell::new(1);
            let left = Cell::new(syncs);
            let copied = Cell::new(0);
            let read = copy_what_was_read(
                || live.get(),
                || {
                    copied.set(live.get());
                    if left.get() > 0 {
                        left.set(left.get() - 1);
                        live.set(live.get() + 1);
                    }
                    Ok(())
                }
            )
            .expect("it settles");
            assert_eq!(read, copied.get(), "after {syncs} syncs");
            assert_eq!(read, 1 + syncs);
        }
        let live = Cell::new(0);
        let endless = copy_what_was_read(
            || live.get(),
            || {
                live.set(live.get() + 1);
                Ok(())
            }
        );
        assert!(endless.is_err());
    }

    #[test]
    fn one_waits_for_the_other_unless_cancelled() {
        let mutex = Mutex::new(());
        let first = wait_for(&mutex, || false).expect("free");
        assert!(wait_for(&mutex, || true).is_none());
        std::thread::scope(|scope| {
            let (tell, told) = std::sync::mpsc::channel();
            let mutex = &mutex;
            scope.spawn(move || {
                let _second = wait_for(mutex, || false).expect("in turn");
                tell.send(()).expect("told");
            });
            let early =
                told.recv_timeout(std::time::Duration::from_millis(250));
            assert!(early.is_err());
            drop(first);
            told.recv().expect("it went on");
        });
    }

    #[test]
    fn dependency_names_cover_every_recorded_form() {
        let name = |dep: &str| dependency_name(dep);
        assert_eq!(name("@core/libfoo@>=1").as_deref(), Some("libfoo"));
        assert_eq!(name("libfoo").as_deref(), Some("libfoo"));
        assert_eq!(name("libfoo:dev").as_deref(), Some("libfoo"));
        assert_eq!(name("zoi:libfoo:dev").as_deref(), Some("libfoo"));
        assert_eq!(
            name("zoi:#zoidberg@core/libfoo:dev@1.0-1").as_deref(),
            Some("libfoo")
        );
        assert_eq!(name("native:openssl"), None);
        assert_eq!(name("cargo:ripgrep"), None);
    }

    // The exact shapes below are mirrored by
    // `crates/tests/tests/packagekit_argv.rs`, which parses each one
    // with the real `zoi` CLI definition. Keep the two in sync.
    #[test]
    fn zoi_argv_shapes_put_client_values_after_double_dash() {
        let pkgs = vec!["firefox".to_string(), "@core/vim".to_string()];

        assert_eq!(
            zoi_argv("install", &[], &pkgs),
            [
                "install",
                "--yes",
                "--scope",
                "system",
                "--",
                "firefox",
                "@core/vim"
            ]
        );
        assert_eq!(
            zoi_argv("uninstall", &[], &pkgs),
            [
                "uninstall",
                "--yes",
                "--scope",
                "system",
                "--",
                "firefox",
                "@core/vim"
            ]
        );
        assert_eq!(
            zoi_argv("update", &[], &pkgs),
            [
                "update",
                "--yes",
                "--scope",
                "system",
                "--",
                "firefox",
                "@core/vim"
            ]
        );
        assert_eq!(
            zoi_argv("update", &["--all"], &[]),
            ["update", "--yes", "--scope", "system", "--all"]
        );
        assert_eq!(
            zoi_argv("sync", &[], &[]),
            ["sync", "--yes", "--scope", "system"]
        );
    }

    #[test]
    fn option_like_package_names_are_rejected() {
        for bad in ["-x", "--repo=evil", ""] {
            let err = validate_package_names(&[bad.to_string()])
                .expect_err("option-like or empty names must be rejected");
            assert_eq!(pk_code(&err), Some(error_code::PACKAGE_ID_INVALID));
        }
        assert!(
            validate_package_names(&[
                "firefox".to_string(),
                "@core/linux".to_string(),
                "#zoidberg@core/vim".to_string()
            ])
            .is_ok()
        );
    }

    #[test]
    fn install_files_requires_absolute_paths() {
        for bad in ["-rf", "relative/file.zpa", "firefox"] {
            let err = validate_file_paths(&[bad.to_string()])
                .expect_err("non-absolute paths must be rejected");
            assert_eq!(pk_code(&err), Some(error_code::INVALID_PACKAGE_FILE));
        }
        assert!(validate_file_paths(&["/tmp/pkg.zpa".to_string()]).is_ok());
    }

    #[test]
    fn can_authorize_maps_polkit_answers_honestly() {
        assert_eq!(authorize_result(true, false), authorize::YES);
        assert_eq!(authorize_result(false, true), authorize::INTERACTIVE);
        assert_eq!(authorize_result(false, false), authorize::NO);
    }

    #[test]
    fn error_codes_match_packagekit_1x() {
        assert_eq!(error_code::NOT_SUPPORTED, 3);
        assert_eq!(error_code::PACKAGE_ID_INVALID, 6);
        assert_eq!(error_code::PACKAGE_NOT_FOUND, 8);
        assert_eq!(error_code::TRANSACTION_ERROR, 16);
        assert_eq!(error_code::NO_PACKAGES_TO_UPDATE, 27);
        assert_eq!(error_code::INVALID_PACKAGE_FILE, 38);
        assert_eq!(error_code::NO_SPACE_ON_DEVICE, 46);
        assert_eq!(error_code::NOT_AUTHORIZED, 48);
        assert_eq!(error_code::PACKAGE_FAILED_TO_INSTALL, 58);
        assert_eq!(error_code::PACKAGE_FAILED_TO_REMOVE, 59);
    }

    /// An installed manifest of `name` (`sub`) from `repo` at `version`.
    fn manifest(
        name: &str,
        sub: Option<&str>,
        repo: &str,
        version: &str
    ) -> zoi_core::types::InstallManifest {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "version": version,
            "sub_package": sub,
            "repo": repo,
            "repo_type": "official",
            "registry_handle": "zoidberg",
            "package_type": "package",
            "description": format!("{name} description"),
            "reason": "Direct",
            "scope": "system",
            "installed_files": []
        }))
        .expect("manifest")
    }

    /// A registry package row of `name` (`sub`) in `repo` at `version`.
    fn available(
        name: &str,
        sub: Option<&str>,
        repo: &str,
        version: &str
    ) -> zoi_core::types::Package {
        zoi_core::types::Package {
            name: name.to_string(),
            sub_package: sub.map(str::to_string),
            repo: repo.to_string(),
            version: Some(version.to_string()),
            description: format!("{name} description"),
            ..Default::default()
        }
    }

    #[test]
    fn package_ids_use_the_packagekit_1_format() {
        // name;version;arch;data: libpackagekit-glib2 1.x rejects any other
        // number of fields.
        let id = package_id("firefox", None, "141.0", "core");
        assert_eq!(id, "firefox;141.0;noarch;core");
        assert_eq!(id.split(';').count(), 4);
        assert_eq!(
            package_id("gcc", Some("libgcc"), "14.2", "installed:core"),
            "gcc:libgcc;14.2;noarch;installed:core"
        );
    }

    #[test]
    fn installed_and_available_ids_differ_in_their_data() {
        let m = manifest("gnome-text-editor", None, "main/gnome", "48.1");
        assert_eq!(
            installed_id(&m),
            "gnome-text-editor;48.1;noarch;installed:main/gnome"
        );
        let p = available("gnome-text-editor", None, "main/gnome", "48.2");
        assert_eq!(
            available_id(&p, "48.2"),
            "gnome-text-editor;48.2;noarch;main/gnome"
        );
        let sub = available("audit", Some("plugins"), "core", "4.2.2");
        assert_eq!(
            available_id(&sub, "4.2.2"),
            "audit:plugins;4.2.2;noarch;core"
        );
    }

    #[test]
    fn package_names_are_extracted_from_full_ids() {
        assert_eq!(PkId::parse("firefox;141.0;noarch;core").name, "firefox");
        assert_eq!(PkId::parse("firefox").name, "firefox");
        // Whitespace from a hand-built id must not leak through.
        assert_eq!(PkId::parse("  vim;9.1  ").name, "vim");
        let sub = PkId::parse("gcc:libgcc;14.2;noarch;core");
        assert_eq!(sub.name, "gcc");
        assert_eq!(sub.sub.as_deref(), Some("libgcc"));
    }

    #[test]
    fn full_ids_keep_their_version_and_repository() {
        // The package a frontend picked, not whatever is newest elsewhere.
        assert_eq!(
            PkId::parse("firefox;141.0;noarch;core").source(),
            "@core/firefox@141.0"
        );
        // The five-field ids of PackageKit 2 still work.
        assert_eq!(
            PkId::parse("firefox;141.0;noarch;core;").source(),
            "@core/firefox@141.0"
        );
        assert_eq!(PkId::parse("firefox").source(), "firefox");
        assert_eq!(PkId::parse("vim;9.1;noarch;").source(), "vim@9.1");
        // `installed` is PackageKit's origin for installed packages, and
        // `installed:<repo>` names the repository.
        assert_eq!(PkId::parse("vim;9.1;noarch;installed").source(), "vim@9.1");
        assert_eq!(
            PkId::parse("vim;9.1;noarch;installed:core").source(),
            "@core/vim@9.1"
        );
        assert_eq!(
            PkId::parse("gnome-text-editor;48.2;noarch;main/gnome").source(),
            "@main/gnome/gnome-text-editor@48.2"
        );
        assert_eq!(
            PkId::parse("audit:plugins;4.2.2;noarch;core").source(),
            "@core/audit:plugins@4.2.2"
        );
        assert_eq!(PkId::parse("audit:plugins").source(), "audit:plugins");
    }

    #[test]
    fn ids_round_trip_through_parse() {
        let m = manifest("audit", Some("main"), "core", "4.2.2");
        let id = installed_id(&m);
        let parsed = PkId::parse(&id);
        assert!(parsed.matches(&m), "{id}");
        assert_eq!(pk_name(&parsed.name, parsed.sub.as_deref()), "audit:main");

        let p = available("gnome-text-editor", None, "main/gnome", "48.2");
        assert!(PkId::parse(&available_id(&p, "48.2")).matches_available(&p));
    }

    #[test]
    fn catalog_pkgnames_resolve_to_ids_with_the_same_name() {
        // What GNOME Software and Discover do with a component's
        // <pkgname>: Resolve it, then match the answers by name.
        let installed = vec![
            manifest("htop", None, "main", "3.5.3"),
            manifest("audit", Some("main"), "core", "4.2.2"),
        ];
        let available = vec![
            available("htop", None, "main", "3.5.3"),
            available("htop-extras", None, "main", "1.0"),
            available("audit", None, "core", "4.2.2"),
            available("audit", Some("main"), "core", "4.2.2"),
            available("audit", Some("plugins"), "core", "4.2.2"),
            available("gnome-text-editor", None, "main/gnome", "48.2"),
        ];
        let names: Vec<String> = [
            "htop",
            "audit:main",
            "audit:plugins",
            "gnome-text-editor",
            "missing"
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let entries =
            resolve_entries(&names, filter::NONE, &installed, &available);
        let got: Vec<(u32, &str)> =
            entries.iter().map(|(i, id, _)| (*i, id.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (info::INSTALLED, "htop;3.5.3;noarch;installed:main"),
                (info::INSTALLED, "audit:main;4.2.2;noarch;installed:core"),
                (info::AVAILABLE, "audit:plugins;4.2.2;noarch;core"),
                (info::AVAILABLE, "gnome-text-editor;48.2;noarch;main/gnome"),
            ]
        );
        for ((_, id, _), name) in entries.iter().zip(&names) {
            assert_eq!(id.split(';').next(), Some(name.as_str()));
        }
    }

    #[test]
    fn an_exact_name_is_never_answered_with_a_prefix_match() {
        let installed = vec![manifest("htop-extras", None, "main", "1.0")];
        let available = vec![available("htop", None, "main", "3.5.3")];
        let entries = resolve_entries(
            &["htop".to_string()],
            filter::NONE,
            &installed,
            &available
        );
        assert_eq!(
            entries.first().map(|(i, id, _)| (*i, id.as_str())),
            Some((info::AVAILABLE, "htop;3.5.3;noarch;main"))
        );
        // With nothing named exactly so, the prefix still finds it.
        let entries = resolve_entries(
            &["htop-ex".to_string()],
            filter::NONE,
            &installed,
            &available
        );
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn nested_repositories_count_as_active() {
        let active = vec!["core".to_string(), "main".to_string()];
        assert!(repo_is_active("main", &active));
        assert!(repo_is_active("main/gnome", &active));
        assert!(!repo_is_active("mainline", &active));
        assert!(!repo_is_active("extra", &active));
    }

    #[test]
    fn repository_qualified_requests_are_left_intact() {
        // `@` marks a Zoi repository-qualified reference, not a PackageKit id.
        // Rewriting it would break the request.
        assert_eq!(PkId::parse("@core/linux").source(), "@core/linux");
        assert_eq!(
            PkId::parse("#zoidberg@core/linux").name,
            "#zoidberg@core/linux"
        );
    }

    #[test]
    fn installed_filters_are_honoured() {
        assert!(filter_allows(filter::NONE, true));
        assert!(filter_allows(filter::NONE, false));
        assert!(filter_allows(filter::INSTALLED, true));
        assert!(!filter_allows(filter::INSTALLED, false));
        assert!(!filter_allows(filter::NOT_INSTALLED, true));
        assert!(filter_allows(filter::NOT_INSTALLED, false));
        assert!(filter_allows(filter::NEWEST, true));
    }

    #[test]
    fn dependency_entries_name_their_package() {
        assert_eq!(
            dependency_name("zoi:#zoidberg@core/glibc@2.40").as_deref(),
            Some("glibc")
        );
        assert_eq!(
            dependency_name("zoi:#zoidberg@core/gcc:libgcc@14").as_deref(),
            Some("gcc")
        );
        assert_eq!(dependency_name("native:openssl"), None);
    }

    #[test]
    fn only_download_is_refused_and_simulate_is_not() {
        assert!(unsupported_flags(transaction_flag::ONLY_DOWNLOAD).is_some());
        assert!(unsupported_flags(transaction_flag::SIMULATE).is_none());
        assert!(unsupported_flags(transaction_flag::ONLY_TRUSTED).is_none());
        assert_eq!(transaction_flag::SIMULATE, 4);
        assert_eq!(transaction_flag::ONLY_DOWNLOAD, 8);
    }

    #[test]
    fn cancel_is_refused_once_zoi_finishes() {
        let mut state = TransactionState::new(role::INSTALL_PACKAGES);
        state.mutating = true;
        assert!(state.can_cancel(), "queued work can be cancelled");
        state.committed = true;
        assert!(!state.cancel(), "zoi is finishing");
        assert!(!state.cancel_requested);
        let mut done = TransactionState::new(role::GET_PACKAGES);
        done.finished = true;
        assert!(!done.can_cancel(), "a finished transaction cannot be");
    }

    #[test]
    fn update_filter_interpretation() {
        assert!(filter_wants_installed(filter::INSTALLED));
        assert!(!filter_wants_available(filter::INSTALLED));

        assert!(filter_wants_available(filter::NOT_INSTALLED));
        assert!(!filter_wants_installed(filter::NOT_INSTALLED));

        // NEITHER set means "everything", which both helpers must report as
        // false so `do_get_packages` falls through to the all-packages path.
        assert!(!filter_wants_installed(filter::NONE));
        assert!(!filter_wants_available(filter::NONE));
    }

    #[test]
    fn filter_bits_match_the_specification() {
        // These are bit flags and frontends pass them by value.
        assert_eq!(filter::NONE, 2);
        assert_eq!(filter::INSTALLED, 4);
        assert_eq!(filter::NOT_INSTALLED, 8);
        assert_eq!(filter::DEVEL, 16);
    }

    #[test]
    fn info_enum_values_match_the_specification() {
        assert_eq!(info::UNKNOWN, 0);
        assert_eq!(info::INSTALLED, 1);
        assert_eq!(info::AVAILABLE, 2);
        assert_eq!(info::NORMAL, 5);
        assert_eq!(info::SECURITY, 8);
        assert_eq!(info::BLOCKED, 9);
        assert_eq!(info::INSTALLING, 12);
        assert_eq!(info::REMOVING, 13);
        assert_eq!(info::UPDATING, 11);
    }

    #[test]
    fn status_enum_values_match_the_specification() {
        assert_eq!(status::UNKNOWN, 0);
        assert_eq!(status::WAIT, 1);
        assert_eq!(status::RUNNING, 3);
        assert_eq!(status::QUERY, 4);
        assert_eq!(status::FINISHED, 18);
        assert_eq!(status::CANCEL, 19);
    }

    #[test]
    fn exit_enum_values_match_the_specification() {
        assert_eq!(exit::UNKNOWN, 0);
        assert_eq!(exit::SUCCESS, 1);
        assert_eq!(exit::FAILED, 2);
        assert_eq!(exit::CANCELLED, 3);
    }

    #[test]
    fn role_enum_values_match_the_specification() {
        assert_eq!(role::DEPENDS_ON, 2);
        assert_eq!(role::REQUIRED_BY, 7);
        assert_eq!(role::RESOLVE, 17);
        assert_eq!(role::GET_OLD_TRANSACTIONS, 28);
        assert_eq!(error_code::TRANSACTION_CANCELLED, 17);
        assert_eq!(error_code::CANNOT_CANCEL, 25);
        assert_eq!(role::GET_PACKAGES, 5);
        assert_eq!(role::INSTALL_PACKAGES, 11);
        assert_eq!(role::REFRESH_CACHE, 13);
        assert_eq!(role::REMOVE_PACKAGES, 14);
        assert_eq!(role::SEARCH_NAME, 21);
        assert_eq!(role::UPDATE_PACKAGES, 22);
    }

    #[test]
    fn search_requires_every_term_to_match() {
        let terms = vec!["gnome".to_string(), "power".to_string()];

        assert!(matches_terms(
            "gnome-power-manager",
            "Power manager",
            &terms,
            false
        ));
        // AND semantics: a name matching only one term must not match.
        assert!(!matches_terms("powertop", "Power", &terms, false));
    }

    #[test]
    fn detail_search_also_inspects_the_description() {
        let terms = vec!["browser".to_string()];

        // SearchDetails looks past the name into the description.
        assert!(matches_terms("firefox", "A web browser", &terms, true));
        // SearchNames does not, which is the documented difference between
        // them.
        assert!(!matches_terms("firefox", "A web browser", &terms, false));
        // A name match satisfies both.
        assert!(matches_terms(
            "firefox-esr",
            "whatever",
            &["firefox".to_string()],
            false
        ));
    }

    #[test]
    fn search_is_case_insensitive() {
        assert!(matches_terms(
            "Firefox",
            "",
            &["firefox".to_string()],
            false
        ));
    }

    #[test]
    fn transaction_paths_are_unique_and_ordered() {
        let root = PackageKitRoot::new();

        let (first, _) = root.new_transaction_path().expect("path");
        let (second, _) = root.new_transaction_path().expect("path");

        assert_ne!(first, second);
        assert!(first.starts_with(ROOT_PATH));
        // Monotonic ids, so the transaction list reads chronologically.
        let mut paths = root.transaction_paths();
        paths.sort();
        let mut sorted = root.transaction_paths();
        sorted.sort_by_key(|p| p.rsplit('/').next().unwrap_or("").to_string());
        assert_eq!(paths, sorted);
        assert_eq!(root.transaction_paths().len(), 2);
    }

    #[test]
    fn locked_reports_busy_only_while_work_runs() {
        let root = PackageKitRoot::new();

        // A queued transaction is not holding anything.
        let (_, state) = root.new_transaction_path().expect("path");
        assert!(!root.locked());

        state.lock().expect("state lock").status = status::INSTALL;
        assert!(
            root.locked(),
            "a frontend must be told when the backend is busy"
        );

        state.lock().expect("state lock").status = status::FINISHED;
        assert!(!root.locked());
    }

    #[test]
    fn progress_never_reports_false_completion() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter =
            Reporter::new("/org/freedesktop/PackageKit/0", state.clone());
        let percentage = || state.lock().expect("state lock").percentage;

        reporter.set_percentage(50);
        assert_eq!(percentage(), 50);

        // A client seeing 100% may hide its progress UI, so the reporter must
        // hold below 100 while work continues.
        reporter.set_percentage(100);
        assert_eq!(percentage(), 99);
    }

    #[test]
    fn cancellation_is_recorded_and_reported() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter =
            Reporter::new("/org/freedesktop/PackageKit/0", state.clone());

        assert!(!reporter.cancel_requested());
        state.lock().expect("state lock").cancel_requested = true;
        assert!(reporter.cancel_requested());
    }

    #[test]
    fn cancel_stops_the_running_zoi_once() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("it runs");
        let mut state = TransactionState::new(role::INSTALL_PACKAGES);
        state.running = i32::try_from(child.id()).ok();
        assert!(state.cancel());
        let status = child.wait().expect("it ends");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(nix::sys::signal::Signal::SIGTERM as i32)
        );
        assert_eq!(state.status, status::CANCEL);
        // Nobody is told a second time.
        state.running = None;
        assert!(state.cancel(), "asking again is no error");
    }

    #[test]
    fn what_zoi_tells_reaches_the_client() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter =
            Reporter::new("/org/freedesktop/PackageKit/0", state.clone());
        let tell = |lines: &[&str]| {
            follow(lines.join("\n").as_bytes(), "update", &reporter)
        };
        let seen = || {
            let state = state.lock().expect("state lock");
            (state.status, state.percentage, state.can_cancel())
        };

        let ended = tell(&[
            r#"{"event":"start","format":1,"zoi":"1.40.0"}"#,
            "no line of this output",
            r#"{"event":"phase","phase":"download","cancel":"now","percent":7}"#
        ]);
        assert_eq!(ended, None, "it was ended");
        assert_eq!(seen(), (status::DOWNLOAD, 7, true));

        let package = concat!(
            r##"{"event":"package","package":"#extra@main/gcc:libs","##,
            r#""version":"1_15.2-3","state":"install","percent":60}"#
        );
        tell(&[
            r#"{"event":"phase","phase":"change","cancel":"undo"}"#,
            package
        ]);
        assert_eq!(seen(), (status::UPDATE, 60, true));
        assert_eq!(
            state.lock().expect("state lock").last_package,
            "gcc:libs;15.2;noarch;#extra@main"
        );

        let ended = tell(&[
            r#"{"event":"phase","phase":"finish","cancel":"no","percent":95}"#,
            concat!(
                r#"{"event":"end","ok":false,"changed":"undone","#,
                r#""code":"no-space","message":"full","percent":95}"#
            )
        ]);
        assert_eq!(seen(), (status::CLEANUP, 95, false));
        let ended = ended.expect("it tells how it ended");
        assert_eq!(ended.changed, Changed::Undone);
        assert_eq!(
            failure_code(ended.code),
            Some(error_code::NO_SPACE_ON_DEVICE)
        );
        assert_eq!(ended.message.as_deref(), Some("full"));
    }

    #[test]
    fn packages_zoi_names_have_the_ids_clients_know() {
        let name = "#zoidberg@main/gnome/gnome-text-editor";
        let id = |removed| told_id(name, "48.2-1", removed, Some("zoidberg"));
        assert_eq!(
            id(false).as_deref(),
            Some("gnome-text-editor;48.2;noarch;main/gnome")
        );
        assert_eq!(
            id(true).as_deref(),
            Some("gnome-text-editor;48.2;noarch;installed:main/gnome")
        );
        assert_eq!(told_id("/tmp/a.zpa", "1-1", false, None), None);
    }

    #[test]
    fn touch_records_and_deduplicates_packages() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter =
            Reporter::new("/org/freedesktop/PackageKit/0", state.clone());

        reporter.touch("firefox;1;noarch;core", info::INSTALLING);
        reporter.touch("firefox;1;noarch;core", info::INSTALLING);

        let s = state.lock().expect("state lock");
        assert_eq!(s.packages.len(), 1, "duplicates must collapse");
        assert_eq!(s.last_package, "firefox;1;noarch;core");
    }

    #[test]
    fn finish_is_emitted_at_most_once() {
        // Signals are emitted only when a connection exists, so this exercises
        // the state machine rather than the transport.
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter =
            Reporter::new("/org/freedesktop/PackageKit/0", state.clone());

        reporter.succeed();
        assert!(state.lock().expect("state lock").finished);

        // A second call must not flip it back or emit another Finished.
        reporter.succeed();
        let state = state.lock().expect("state lock");
        assert!(state.finished);
        assert_eq!(state.status, status::FINISHED);
    }

    #[test]
    fn failure_records_an_error_and_marks_finished() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter =
            Reporter::new("/org/freedesktop/PackageKit/0", state.clone());

        reporter.fail(error_code::TRANSACTION_ERROR, "boom".into());

        let s = state.lock().expect("state lock");
        assert!(s.finished);
        assert_eq!(s.status, status::FINISHED);
        assert_eq!(
            s.error,
            Some((error_code::TRANSACTION_ERROR, "boom".into()))
        );
    }

    #[test]
    fn interface_names_match_the_specification() {
        assert_eq!(BUS_NAME, "org.freedesktop.PackageKit");
        assert_eq!(ROOT_PATH, "/org/freedesktop/PackageKit");
        assert_eq!(IFACE_ROOT, "org.freedesktop.PackageKit");
        assert_eq!(IFACE_TRANSACTION, "org.freedesktop.PackageKit.Transaction");
    }

    #[test]
    fn advertised_capabilities_are_a_subset_of_what_is_honoured() {
        // Every role claimed in the `Roles` property must have a method behind
        // it, or a frontend will call something that answers with an error.
        for bit in 0..64 {
            if SUPPORTED_ROLES & (1 << bit) == 0 {
                continue;
            }
            let claimed = bit;
            let known = [
                role::GET_PACKAGES,
                role::GET_DETAILS,
                role::GET_FILES,
                role::GET_UPDATES,
                role::GET_UPDATE_DETAIL,
                role::GET_DISTRO_UPGRADES,
                role::GET_REPO_LIST,
                role::INSTALL_PACKAGES,
                role::REMOVE_PACKAGES,
                role::UPDATE_PACKAGES,
                role::REFRESH_CACHE,
                role::SEARCH_NAME,
                role::SEARCH_DETAILS,
                role::WHAT_PROVIDES,
                role::DOWNLOAD_PACKAGES,
                role::RESOLVE,
                role::DEPENDS_ON,
                role::REQUIRED_BY,
                role::GET_OLD_TRANSACTIONS,
                role::INSTALL_FILES,
                role::UPGRADE_SYSTEM
            ];
            assert!(
                known.contains(&claimed),
                "role bit {claimed} is advertised but not implemented"
            );
        }
    }

    #[test]
    fn download_is_not_advertised_because_it_is_unsupported() {
        // DownloadPackages answers NOT_SUPPORTED, so claiming the role would
        // make a frontend try it and then show an error.
        assert_eq!(SUPPORTED_ROLES & (1 << role::DOWNLOAD_PACKAGES), 0);
    }

    #[test]
    fn mime_types_describe_zoi_archives() {
        assert!(
            MIME_TYPES.contains(&"application/x-zpa"),
            "local installs need the .zpa mime type"
        );
    }

    #[test]
    fn restart_enum_values_match_the_specification() {
        // A client keeps the worst restart it was told about, so the ordering
        // is part of the contract.
        assert_eq!(restart::UNKNOWN, 0);
        assert_eq!(restart::NONE, 1);
        assert_eq!(restart::APPLICATION, 2);
        assert_eq!(restart::SESSION, 3);
        assert_eq!(restart::SYSTEM, 4);
    }

    #[test]
    fn failures_are_classified_into_specific_error_codes() {
        // A specific code lets a frontend offer the right remedy; a generic one
        // just says "something went wrong".
        assert_eq!(
            classify_failure("Package 'nope' not found in any registry"),
            error_code::PACKAGE_NOT_FOUND
        );
        assert_eq!(
            classify_failure("failed to resolve dependencies: conflict"),
            error_code::DEP_RESOLUTION_FAILED
        );
        assert_eq!(
            classify_failure("GPG signature verification failed"),
            error_code::GPG_FAILURE
        );
        assert_eq!(
            classify_failure("1 advisory affects this package"),
            error_code::PACKAGE_FAILED_TO_INSTALL
        );
        // Anything unrecognised falls through rather than guessing.
        assert_eq!(
            classify_failure("something entirely unexpected"),
            error_code::TRANSACTION_ERROR
        );
        assert_eq!(classify_failure(""), error_code::TRANSACTION_ERROR);
    }

    #[test]
    fn classification_is_case_insensitive() {
        assert_eq!(
            classify_failure("PACKAGE NOT FOUND"),
            error_code::PACKAGE_NOT_FOUND
        );
    }

    #[test]
    fn distro_id_uses_the_specified_three_part_form() {
        // id;version;arch. An empty version is correct for a rolling
        // distribution that has no numbered releases.
        assert_eq!(DISTRO_ID.split(';').count(), 3);
        assert!(DISTRO_ID.starts_with("zoios;"));
    }

    #[test]
    fn advertised_filters_are_all_honoured() {
        // Claiming a filter the query path ignores would make a frontend apply
        // a filter that silently does nothing.
        for bit in [
            filter::INSTALLED,
            filter::NOT_INSTALLED,
            filter::BASENAME,
            filter::NOT_BASENAME,
            filter::NEWEST,
            filter::NOT_NEWEST,
            filter::DEVEL,
            filter::NOT_DEVEL
        ] {
            assert!(
                SUPPORTED_FILTERS & bit != 0,
                "filter bit {bit} must be advertised to be used"
            );
        }
    }

    /// A transaction object of the client `sender`, and its state.
    fn transaction(
        sender: &str
    ) -> (PackageKitTransaction, Arc<Mutex<TransactionState>>) {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let transaction = PackageKitTransaction {
            state: state.clone(),
            transaction_path: Arc::new(Mutex::new(format!("{ROOT_PATH}/0"))),
            sender: sender.to_string(),
            uid: 1000
        };
        (transaction, state)
    }

    /// The error code a transaction failed with.
    fn failure(state: &Arc<Mutex<TransactionState>>) -> Option<u32> {
        let state = state.lock().expect("state lock");
        state.error.as_ref().map(|(code, _)| *code)
    }

    #[test]
    fn only_registry_packages_are_accepted_as_ids() {
        for id in [
            "/tmp/x.pkg.lua",
            "./x.pkg.lua",
            "x.pkg.lua",
            "x.pkg.lua;1;noarch;core",
            "x.zpa",
            "tmp/x",
            "https://h/x.pkg.lua",
            "https://h/x",
            "x@https://h/x.pkg.lua",
            "x;1.pkg.lua;noarch;",
            "x;1.zpa:sub;noarch;",
            "x;1;noarch;../../tmp",
            "x;1;noarch;https://h",
            "#git:github.com/a/b@core/x",
            "#handle",
            "@core",
            "--repo=evil",
            "",
            "/tmp/x.manifest.yaml"
        ] {
            let ids = [id.to_string()];
            for sources in [install_sources(&ids), update_sources(&ids)] {
                let (transaction, state) = transaction(":1.5");
                let accepted = transaction.accept_sources(&sources).is_ok();
                // An update drops the version, whatever it was.
                if id.starts_with("x;1.") && sources == ["x"] {
                    assert!(accepted, "{id}");
                    continue;
                }
                assert!(!accepted, "{id}");
                assert_eq!(
                    failure(&state),
                    Some(error_code::PACKAGE_ID_INVALID),
                    "{id}"
                );
            }
        }
        for id in [
            "firefox",
            "firefox;1;noarch;main/gnome",
            "firefox;1_2.0~rc1-3;noarch;installed:core",
            "audit:plugins;4.2.2;noarch;core",
            "libstdc++;14;noarch;#mine@main",
            "@core/name",
            "#zoidberg@core/python/six@1.0"
        ] {
            let ids = [id.to_string()];
            for sources in [install_sources(&ids), update_sources(&ids)] {
                let (transaction, state) = transaction(":1.5");
                assert!(
                    transaction.accept_sources(&sources).is_ok(),
                    "{sources:?}"
                );
                assert_eq!(failure(&state), None);
            }
        }
    }

    #[test]
    fn a_transaction_does_one_thing_for_its_creator() {
        let (transaction, state) = transaction(":1.5");
        for other in [Some(":1.6"), None] {
            assert!(matches!(
                transaction.claim_for(other, role::GET_UPDATES),
                Err(zbus::fdo::Error::AccessDenied(_))
            ));
        }
        assert_eq!(state.lock().expect("state lock").role, role::UNKNOWN);

        transaction
            .claim_for(Some(":1.5"), role::INSTALL_PACKAGES)
            .expect("its creator uses it");
        transaction
            .claim_for(Some(":1.5"), role::GET_UPDATES)
            .expect_err("it has a role");
        let state = state.lock().expect("state lock");
        assert_eq!(state.role, role::INSTALL_PACKAGES);
        assert!(!state.finished);
    }

    #[test]
    fn asking_the_daemon_to_quit_keeps_the_transactions() {
        let root = PackageKitRoot::new();
        root.new_transaction_path().expect("path");
        root.suggest_daemon_quit();
        assert_eq!(root.transaction_paths().len(), 1);
    }

    #[test]
    fn only_idle_transactions_expire() {
        let later = Instant::now()
            + std::time::Duration::from_secs(TRANSACTION_IDLE_TIMEOUT_SECS + 5);
        let mut state = TransactionState::new(role::UNKNOWN);
        assert!(!state.is_expired(Instant::now()));
        assert!(state.is_expired(later), "it was never used");

        assert!(state.claim(role::UPDATE_PACKAGES));
        assert!(!state.is_expired(later), "it is running");

        assert!(state.finish());
        assert!(!state.is_expired(Instant::now()), "it just finished");
        assert!(state.is_expired(later));
    }

    #[test]
    fn a_new_transaction_does_not_remove_a_running_one() {
        let long_ago = Instant::now().checked_sub(
            std::time::Duration::from_secs(TRANSACTION_IDLE_TIMEOUT_SECS + 5)
        );
        // The clock of a machine that just started does not go back so far.
        let Some(long_ago) = long_ago else {
            return;
        };
        let root = PackageKitRoot::new();
        let (running, state) = root.new_transaction_path().expect("path");
        {
            let mut state = state.lock().expect("state lock");
            assert!(state.claim(role::UPDATE_PACKAGES));
            state.started = long_ago;
        }
        let (unused, state) = root.new_transaction_path().expect("path");
        state.lock().expect("state lock").idle_since = Some(long_ago);

        root.new_transaction_path().expect("path");
        let paths = root.transaction_paths();
        assert!(paths.contains(&running));
        assert!(!paths.contains(&unused));
    }

    #[test]
    fn clients_are_told_what_changes_while_a_transaction_runs() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter = Reporter::new("/org/freedesktop/PackageKit/0", state);
        let sent =
            || std::mem::take(&mut *reporter.sent.lock().expect("signals"));

        reporter.set_status(status::DOWNLOAD);
        assert_eq!(sent(), ["PropertiesChanged"]);
        reporter.set_status(status::DOWNLOAD);
        assert!(sent().is_empty(), "nothing changed");
        reporter.set_percentage(10);
        assert_eq!(sent(), ["PropertiesChanged"]);
        reporter.touch("firefox;1;noarch;core", info::INSTALLING);
        assert_eq!(sent(), ["PropertiesChanged", "Packages", "ItemProgress"]);
        // The client libraries reject these as package ids.
        reporter.touch("@core/firefox@1", info::INSTALLING);
        reporter.touch("/tmp/firefox.zpa", info::INSTALLING);
        assert_eq!(sent(), [] as [std::string::String; 0]);
        reporter.succeed();
        assert_eq!(sent(), ["PropertiesChanged", "Finished"]);
    }

    #[test]
    fn the_changed_properties_are_named_as_the_interface_has_them() {
        let mut state = TransactionState::new(role::UNKNOWN);
        let before = state.visible();
        assert!(changed_properties(&before, &before).is_empty());
        state.role = role::INSTALL_PACKAGES;
        state.status = status::INSTALL;
        state.percentage = 40;
        state.last_package = "firefox;1;noarch;core".to_string();
        state.committed = true;
        let changed = changed_properties(&before, &state.visible());
        let mut names: Vec<&str> = changed.keys().copied().collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["AllowCancel", "LastPackage", "Percentage", "Role", "Status"]
        );
    }

    #[test]
    fn a_change_of_packages_is_announced() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter = Reporter::new("/org/freedesktop/PackageKit/0", state);
        announce_changed_packages(&reporter);
        assert_eq!(
            *reporter.sent.lock().expect("signals"),
            ["InstalledChanged", "UpdatesChanged"]
        );
    }

    #[test]
    fn no_distribution_upgrade_is_reported() {
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter = Reporter::new("/org/freedesktop/PackageKit/0", state);
        do_get_distro_upgrades(&reporter).expect("answered");
        assert_eq!(
            *reporter.sent.lock().expect("signals"),
            ["PropertiesChanged"]
        );
    }

    #[test]
    fn details_have_the_keys_clients_read() {
        let installed = [manifest("htop", None, "main", "3.5.3")];
        // Its registry is named, or the default one's would be looked up in
        // the configuration of the machine.
        let mut pkg = available("htop", None, "main", "3.6");
        pkg.registry_handle = Some("no-such-registry".to_string());
        pkg.license = "GPL-2.0-only".to_string();
        let details =
            package_details("htop;3.5.3;noarch;main", &installed, &[pkg]);
        let id = "htop;3.5.3;noarch;installed:main";
        for (key, value) in [
            ("package-id", id),
            ("package_id", id),
            ("description", "htop description"),
            ("detail", "htop description"),
            ("summary", "htop description"),
            ("license", "GPL-2.0-only"),
            ("url", "")
        ] {
            assert_eq!(details.get(key), Some(&owned_str(value)), "{key}");
        }
        assert!(details.contains_key("size") && details.contains_key("group"));
    }

    /// An advisory for the versions in `range`.
    fn advisory(id: &str, range: &str) -> zoi_core::types::Advisory {
        zoi_core::types::Advisory {
            id: id.to_string(),
            package: "htop".to_string(),
            sub_package: None,
            summary: "a flaw".to_string(),
            severity: zoi_core::types::Severity::High,
            cvss: None,
            affected_range: range.to_string(),
            fixed_in: None,
            description: "What it does.".to_string(),
            references: Some(vec!["https://example.invalid/1".to_string()])
        }
    }

    #[test]
    fn update_details_name_the_advisories_an_update_fixes() {
        let installed = manifest("htop", None, "main", "3.5.3");
        let current = advisory("ZSA-2", "<3.6");
        let new = zoi_core::version::FullVersion::parse("3.6-1");
        assert!(is_fixed(&current, &installed, new));
        // It is not about the installed build, or still about the new one.
        for range in ["<3.0", "<4", "what is this"] {
            assert!(!is_fixed(&advisory("ZSA-1", range), &installed, new));
        }
        // Every one makes it a security update, however bad it is.
        let mut low = current.clone();
        low.severity = zoi_core::types::Severity::Low;
        let info = |of: &[_]| update_info_from_advisories(of);
        assert_eq!(info(&[]), None);
        assert_eq!(info(&[low.clone()]), Some(info::SECURITY));
        let mut critical = current.clone();
        critical.severity = zoi_core::types::Severity::Critical;
        assert_eq!(info(&[critical, low]), Some(info::CRITICAL));

        let id = "htop;3.6;noarch;main";
        let detail = update_detail(
            id,
            &installed,
            &[current],
            Some("https://htop.example".to_string())
        );
        assert_eq!(detail.0, id);
        assert_eq!(detail.1, ["htop;3.5.3;noarch;installed:main"]);
        assert_eq!(detail.3, ["https://htop.example"]);
        assert_eq!(detail.5, ["https://example.invalid/1"]);
        assert_eq!(detail.6, restart::NONE);
        assert_eq!(detail.7, "ZSA-2: a flaw\n\nWhat it does.");
        // What the client libraries unpack.
        assert_eq!(
            <UpdateDetail as zbus::Type>::SIGNATURE.to_string(),
            "(sasasasasasussuss)"
        );
    }

    #[test]
    fn packages_of_added_registries_keep_their_registry() {
        let mut pkg = available("tool", None, "main", "1.0");
        pkg.registry_handle = Some("mine".to_string());
        let id = available_id(&pkg, "1.0");
        assert_eq!(id, "tool;1.0;noarch;#mine@main");
        let parsed = PkId::parse(&id);
        assert_eq!(parsed.source(), "#mine@main/tool@1.0");
        assert!(parsed.matches_available(&pkg));

        // Neither the default registry's nor another one's of that name.
        assert!(
            !parsed.matches_available(&available("tool", None, "main", "1.0"))
        );
        assert!(!parsed.matches(&manifest("tool", None, "main", "1.0")));
        assert_eq!(added_registry("mine", Some("zoidberg")), Some("mine"));
        assert_eq!(added_registry("zoidberg", Some("zoidberg")), None);
    }

    #[test]
    fn a_background_request_does_not_ask_for_a_password() {
        let hints = |hints: &[&str]| -> Vec<String> {
            hints.iter().map(ToString::to_string).collect()
        };
        assert!(allows_interaction(&[]));
        assert!(allows_interaction(&hints(&["interactive=true"])));
        assert!(!allows_interaction(&hints(&[
            "locale=C",
            "interactive=false"
        ])));
    }

    #[test]
    fn a_shutdown_is_held_off_only_while_packages_change() {
        let packages = ["htop".to_string()];
        assert!(changes_packages(&zoi_argv("install", &[], &packages)));
        assert!(changes_packages(&zoi_argv("uninstall", &[], &packages)));
        assert!(changes_packages(&zoi_argv("update", &["--all"], &[])));
        assert!(!changes_packages(&zoi_argv(
            "update",
            &["--all", "--download-only"],
            &[]
        )));
        assert!(!changes_packages(&zoi_argv("sync", &[], &[])));
    }

    #[test]
    fn the_bus_policy_allows_every_interface() {
        let policy = include_str!("../org.freedesktop.PackageKit.conf");
        let interfaces: Vec<&str> = include_str!("packagekit.rs")
            .lines()
            .filter_map(|line| {
                line.strip_prefix("#[zbus::interface(name = \"")?
                    .strip_suffix("\")]")
            })
            .collect();
        assert_eq!(interfaces.len(), 3, "{interfaces:?}");
        for interface in interfaces {
            assert!(
                policy.contains(&format!("send_interface=\"{interface}\"/>")),
                "the bus would refuse calls to {interface}"
            );
        }
    }

    #[test]
    fn a_requested_stop_is_not_undone_by_systemd() {
        // `zoid stop` ends the daemon with status 0, or with SIGTERM.
        assert!(
            include_str!("../zoid.service")
                .lines()
                .any(|line| line == "RestartPreventExitStatus=0 SIGTERM")
        );
    }

    #[test]
    fn a_new_transaction_forgets_what_was_resolved_before() {
        let before = zoi_core::utils::run_cache_generation();
        let state = Arc::new(Mutex::new(TransactionState::new(role::UNKNOWN)));
        let reporter = Reporter::new("/org/freedesktop/PackageKit/0", state);
        let (done, wait) = std::sync::mpsc::channel();
        spawn(&reporter, move |_| {
            done.send(zoi_core::utils::run_cache_generation())?;
            Ok(())
        });
        let during = wait
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the worker ran");
        assert!(during > before);
    }
}
