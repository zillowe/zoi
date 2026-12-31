use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Display;
use std::path::PathBuf;

use serde::{Deserialize, Serialize, Serializer};

use crate::shared::Shared;

/// Serializes a map in the order of its keys. A `HashMap` has another order in
/// every process, so the files a registry publishes would change each time they
/// are generated.
fn sorted<K, V, S>(
    map: &HashMap<K, V>,
    serializer: S
) -> Result<S::Ok, S::Error>
where
    K: Ord + Serialize,
    V: Serialize,
    S: Serializer
{
    serializer.collect_map(map.iter().collect::<BTreeMap<_, _>>())
}

/// [`sorted`] for a map that may be missing.
fn sorted_opt<K, V, S>(
    map: &Option<HashMap<K, V>>,
    serializer: S
) -> Result<S::Ok, S::Error>
where
    K: Ord + Serialize,
    V: Serialize,
    S: Serializer
{
    match map {
        Some(map) => sorted(map, serializer),
        None => serializer.serialize_none()
    }
}

/// Represents the severity level of a security advisory.
#[derive(
    Debug,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Clone,
    Copy,
    Default,
)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Low severity.
    #[default]
    Low,
    /// Medium severity.
    Medium,
    /// High severity.
    High,
    /// Critical severity.
    Critical
}

impl Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Severity::Low => write!(f, "Low"),
            Severity::Medium => write!(f, "Medium"),
            Severity::High => write!(f, "High"),
            Severity::Critical => write!(f, "Critical")
        }
    }
}

/// A security advisory containing information about a vulnerability.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Advisory {
    /// The unique identifier for the advisory.
    pub id: String,
    /// The package name affected by the advisory.
    pub package: String,
    /// The sub-package name affected, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_package: Option<String>,
    /// A short summary of the vulnerability.
    pub summary: String,
    /// The severity level of the vulnerability.
    pub severity: Severity,
    /// The CVSS score or vector, if available.
    pub cvss: Option<String>,
    /// The range of versions affected.
    pub affected_range: String,
    /// The version where the vulnerability was fixed.
    pub fixed_in: Option<String>,
    /// A detailed description of the vulnerability.
    pub description: String,
    /// References to external resources about the vulnerability.
    pub references: Option<Vec<String>>
}

/// A simplified vulnerability representation used in package indices.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MiniVulnerability {
    /// The unique identifier for the advisory.
    pub id: String,
    /// The severity level as a string.
    pub severity: String,
    /// The range of versions affected.
    pub affected_range: String,
    /// The version where the vulnerability was fixed.
    pub fixed_in: Option<String>,
    /// A short summary of the vulnerability.
    pub summary: String
}

/// Default version string "1".
fn default_version() -> String {
    "1".to_string()
}

/// Default revision string "1".
fn default_revision() -> String {
    "1".to_string()
}

/// A registry of security advisories.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct AdvisoryRegistry {
    /// The version of the registry format.
    pub version: String,
    /// The last used numerical ID for generating new IDs.
    pub last_id: u32,
    /// The current year for ID generation.
    pub year: u32,
    /// A map of advisory IDs to their corresponding file paths.
    pub advisories: BTreeMap<String, String>
}

/// The installation scope for a package.
#[derive(
    Debug,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Clone,
    Copy,
    Default,
    Hash,
)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// User-specific installation.
    #[default]
    User,
    /// System-wide installation.
    System,
    /// Project-local installation.
    Project
}

impl std::fmt::Display for Scope {
    /// Writes the scope as `--scope` takes it, such as `system`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User => "user",
            Self::System => "system",
            Self::Project => "project"
        })
    }
}

/// How a built artifact should be signed.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum SignMode {
    /// Embed the signature inside the archive as a `manifest.sig` entry
    /// covering the pooled manifest (or the `.pkg.lua` for source bundles),
    /// so authenticity travels with the archive alone.
    #[default]
    Embed,
    /// Write a detached `<archive>.sig` sidecar next to the archive.
    File
}

/// A manifest for a pooled ZPA package.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PooledZpaManifest {
    /// The version of the manifest format.
    pub version: String,
    /// The pool of files included in the package.
    pub pool: BTreeMap<String, PoolFileEntry>,
    /// Mappings from sub-packages to their file entries.
    pub mappings: BTreeMap<String, SubPackageMapping> /* sub_package ->
                                                       * mapping */
}

/// An entry in the file pool of a ZPA package.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PoolFileEntry {
    /// The size of the file in bytes.
    pub size: u64
}

/// Mappings for a sub-package across different scopes.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct SubPackageMapping {
    /// Mappings for each scope.
    pub scopes: BTreeMap<Scope, ScopeMapping>, // scope -> mapping
    /// The symbol versions this sub-package's ELF files need from libraries
    /// it does not ship itself, by library file name (`libc.so.6` ->
    /// `GLIBC_2.38`, ...). Checked against the host's libraries before
    /// installing on a system other than `ZoiOS`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub needs_versions: BTreeMap<String, BTreeSet<String>>,
    /// The shared libraries and pkg-config packages this sub-package
    /// provides and needs, detected when it was built (see
    /// [`crate::autodeps`]). Absent for archives built without detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_deps: Option<crate::autodeps::DetectedDeps>
}

/// Mappings of files, symlinks, and directories within a specific scope.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ScopeMapping {
    /// Files to be mapped in this scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<MappedFile>,
    /// Symlinks to be created in this scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symlinks: Vec<MappedSymlink>,
    /// Directories to be created in this scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<MappedDir>
}

/// A file to be mapped from the pool to a destination path.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MappedFile {
    /// The destination path relative to the scope root.
    pub dest: String,
    /// The hash of the file content in the pool.
    pub hash: String,
    /// The file mode (permissions).
    pub mode: u32,
    /// When the built file was last modified, in seconds since the Unix
    /// epoch. Kept per destination, as one pool object can stand for files
    /// with different times. Missing when the archive records none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u64>,
    /// The owner of the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The group of the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The file capabilities a system-scope install gives it, such as
    /// `cap_net_raw=ep` (see [`crate::capabilities`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<String>
}

/// A symlink to be created.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MappedSymlink {
    /// The path where the symlink will be created.
    pub link: String,
    /// The target path the symlink will point to.
    pub target: String
}

/// A directory to be created.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MappedDir {
    /// The path of the directory.
    pub path: String,
    /// The directory mode (permissions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// The owner of the directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The group of the directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>
}

/// Defines the category of a Zoi package.
#[derive(
    Debug, Serialize, Deserialize, PartialEq, Eq, Clone, Copy, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum PackageType {
    /// A standard software package containing binaries or libraries.
    #[default]
    Package,
    /// A meta-package that groups other packages together via dependencies.
    Collection,
    /// A project template used by `zoi create`.
    App,
    /// A configuration package that modifies Zoi's own settings.
    Extension
}

/// The severity or category of an update notice.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "lowercase")]
pub enum UpdateType {
    /// A general change notice.
    Change,
    /// A critical security vulnerability notice.
    Vulnerability,
    /// A standard software update notice.
    Update
}

/// Information about an update notice.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct UpdateInfo {
    /// The type of update.
    #[serde(rename = "type")]
    pub update_type: UpdateType,
    /// The update message.
    pub message: String
}

/// What a recipe tells the user at the end of a command that installed or
/// updated the package, such as what is left to do by hand.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct Messages {
    /// After the first install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
    /// After an update from a build older than the version each is keyed by
    /// (`[epoch_]version[-revision]`), so that nobody sees one twice.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub update: BTreeMap<String, String>
}

/// Defines a specific configuration change applied by an Extension.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "type")]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionChange {
    /// Clones a third-party Git repository into Zoi's sources.
    RepoGit {
        /// The URL of the repository to add.
        add: String
    },
    /// Replaces the primary registry URL.
    RegistryRepo {
        /// The URL of the registry repository.
        add: String
    },
    /// Adds a supplementary registry.
    RegistryAdd {
        /// The URL of the registry to add.
        add: String
    },
    /// Activates an official repository tier (e.g. "test").
    RepoAdd {
        /// The name of the repository to add.
        add: String
    },
    /// Creates a `zoi.lua` project file in the current directory.
    Project {
        /// The content or configuration for the project.
        add: String
    },
    /// Imports a PGP public key for verification.
    Pgp {
        /// The name of the PGP key.
        name: String,
        /// The PGP public key content.
        key: String
    },
    /// Registers a new global Lua plugin.
    Plugin {
        /// The name of the plugin.
        name: String,
        /// The Lua script content.
        script: String
    },
    /// Registers a new global transaction hook.
    Hook {
        /// The name of the hook.
        name: String,
        /// The hook script content.
        content: String
    }
}

/// Information about an extension and its applied changes.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ExtensionInfo {
    /// The type of extension.
    #[serde(rename = "type")]
    pub extension_type: String,
    /// The list of changes applied by this extension.
    pub changes: Vec<ExtensionChange>
}

/// A package's background service (the `service{}` block), driven by
/// `crate::service`.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Service {
    /// The command Zoi generates a service for, when the package ships no
    /// service file for the system's manager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The service files the package ships, by service manager (`systemd`,
    /// `openrc`, `launchd`, `windows`): unit names, init scripts, launchd
    /// labels or Windows service names.
    #[serde(
        default,
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub units: std::collections::BTreeMap<String, Vec<String>>,
    /// Whether a first install enables the service and starts it.
    #[serde(default)]
    pub run_at_load: bool,
    /// Whether an upgrade restarts the service if it runs, and removing the
    /// package stops it. `false` where that would end the user's session or
    /// cut connections.
    #[serde(default = "enabled", skip_serializing_if = "is_enabled")]
    pub restart: bool,
    /// The working directory for the service.
    pub working_dir: Option<String>,
    /// Environment variables for the service.
    #[serde(serialize_with = "sorted_opt")]
    pub env: Option<HashMap<String, String>>,
    /// Path to the service's standard output log.
    pub log_path: Option<String>,
    /// Path to the service's error log.
    pub error_log_path: Option<String>
}

impl Default for Service {
    fn default() -> Self {
        Self {
            run: None,
            units: std::collections::BTreeMap::new(),
            run_at_load: false,
            restart: true,
            working_dir: None,
            env: None,
            log_path: None,
            error_log_path: None
        }
    }
}

/// The default of a setting that is on.
const fn enabled() -> bool {
    true
}

/// Whether a setting has the default [`enabled`], which is not written.
#[allow(clippy::trivially_copy_pass_by_ref)] // as serde calls it
const fn is_enabled(value: &bool) -> bool {
    *value
}

/// Shell completion configuration.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ShellCompletion {
    /// The shell for which completions are provided (e.g. "bash", "zsh").
    pub shell: String,
    /// The filename of the completion script.
    pub filename: String
}

impl InstallManifest {
    /// The name of this build's directory in the store: the full version,
    /// `[epoch_]version-revision`, so each revision is kept apart.
    pub fn store_version(&self) -> String {
        crate::version::file_version(self.epoch, &self.version, &self.revision)
    }

    /// Converts the `InstallManifest` back into a `Package` blueprint.
    pub fn into_package(self) -> Package {
        Package {
            name: self.name,
            repo: self.repo,
            version: Some(self.version),
            epoch: self.epoch,
            sub_package: self.sub_package,
            package_type: self.package_type,
            registry_handle: Some(self.registry_handle),
            scope: self.scope,
            bins: self.bins,
            conflicts: self.conflicts,
            replaces: self.replaces,
            provides: self.provides,
            detected_deps: self.detected_deps,
            backup: self.backup,
            service: self.service,
            installed_size: self.installed_size,
            ..Default::default()
        }
    }
}

/// Default priority for an alternative that does not declare one.
///
/// 100 matches Debian's default and sits neutrally in the range: anything a
/// distribution considers its preferred implementation registers above it, and
/// a deliberate local downgrade registers below.
fn default_alternative_priority() -> i32 {
    100
}

/// One implementation registered for an alternative command.
///
/// Declared in a package as, for example:
///
/// ```lua
/// alternatives = {
///   { name = "awk", path = "/usr/bin/gawk", link = "/usr/bin/awk", priority = 100 },
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AlternativeEntry {
    /// Name of the alternative group, e.g. `awk`.
    ///
    /// All implementations of one command share this name. The state directory
    /// under `/var/lib/zoi/alternatives` is keyed by it, and
    /// `/etc/alternatives/<name>` is the symlink clients resolve through.
    pub name: String,
    /// Absolute path of this implementation, e.g. `/usr/bin/gawk`.
    pub path: String,
    /// Absolute path of the link to create, e.g. `/usr/bin/awk`.
    pub link: String,
    /// Higher wins. Defaults to 100.
    #[serde(default = "default_alternative_priority")]
    pub priority: i32
}

/// The core package definition blueprint.
///
/// This struct is the Rust representation of the `metadata({...})` block in a
/// `.pkg.lua` file. It defines what a package is, where it comes from, and how
/// it can be installed, but does not represent an actual installation on disk
/// (see `InstallManifest` for that).
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[allow(dead_code)]
pub struct Package {
    /// Unique name of the package.
    pub name: String,
    /// The repository tier this package belongs to (e.g. "core", "main").
    pub repo: String,
    /// The resolved version string.
    pub version: Option<String>,
    /// Forced version precedence (default 0).
    #[serde(default)]
    pub epoch: u32,
    /// Incremental revision for the same upstream version (e.g. for packaging
    /// fixes).
    #[serde(default = "default_revision")]
    pub revision: String,
    /// List of available sub-packages for split-package definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_packages: Option<Vec<String>>,
    /// Default sub-packages to install if none are specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_subs: Option<Vec<String>>,
    /// Map of version channels (e.g. "stable", "nightly") to versions.
    #[serde(serialize_with = "sorted_opt")]
    pub versions: Option<HashMap<String, String>>,
    /// Short summary of the package.
    pub description: String,
    /// The name software centers show ("OBS Studio" for `obs-studio`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What the package is and does, at length, as Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_description: Option<String>,
    /// URL of the package's icon (PNG, SVG or WebP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Pictures of the software, the most telling one first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<PackageScreenshot>,
    /// What the software is for, from [`PACKAGE_CATEGORIES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Project homepage URL.
    pub website: Option<String>,
    /// URL or path to the package README.
    #[serde(default)]
    pub readme: Option<String>,
    /// Upstream Git repository URL.
    #[serde(default)]
    pub git: String,
    /// The maintainer responsible for the Zoi package definition.
    pub maintainer: Maintainer,
    /// The original software author.
    pub author: Option<Author>,
    /// SPDX license identifier.
    #[serde(default)]
    pub license: String,
    /// Supported build types (e.g. "source", "pre-compiled").
    #[serde(default)]
    pub types: Vec<String>,
    /// Supported OS/Arch platforms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<String>>,
    /// CI runner configuration for registry pipelines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<CiConfig>,
    /// Build and runtime dependencies.
    pub dependencies: Option<Dependencies>,
    /// The package category (Package, App, Extension, etc.).
    #[serde(rename = "type", default)]
    pub package_type: PackageType,
    /// Pointer to an alternative package definition.
    pub alt: Option<String>,
    /// The primary/default installation scope for this package.
    #[serde(default)]
    pub scope: Scope,
    /// List of allowed installation scopes. If provided, Zoi will enforce that
    /// the package is only installed into one of these targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<Scope>>,
    /// `scopes` for individual sub-packages, used instead of `scopes` for
    /// that sub-package (see [`Package::apply_sub_package`]); builds make an
    /// archive mapping for each scope a sub-package allows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_scopes: Option<BTreeMap<String, Vec<Scope>>>,
    /// Handle of the registry this package was resolved from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_handle: Option<String>,
    /// For split packages, the name of the specific sub-package to install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_package: Option<String>,
    /// The reason for installing this package (Direct or Dependency).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<InstallReason>,
    /// List of executable binaries provided by the package.
    #[serde(default)]
    pub bins: Option<Vec<String>>,
    /// Alternative implementations this package registers.
    ///
    /// For commands that have several interchangeable implementations, where
    /// the right choice is a system policy rather than something a user picks
    /// at install time. `awk` and `vi` are the classic cases: the
    /// distribution has to put *something* at `/usr/bin/awk`, and which
    /// one that is should be changeable without reinstalling every
    /// implementation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternatives: Option<Vec<AlternativeEntry>>,
    /// List of packages this package is incompatible with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<Vec<String>>,
    /// List of packages that this package replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<Vec<String>>,
    /// List of virtual packages or features that this package provides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provides: Option<Vec<String>>,
    /// `bins` of individual sub-packages, keyed by sub-package name. A
    /// sub-package listed here has exactly these binaries; one that is not
    /// uses `bins`. See [`Package::apply_sub_package`].
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "sorted_opt"
    )]
    pub sub_bins: Option<HashMap<String, Vec<String>>>,
    /// `provides` of individual sub-packages, keyed by sub-package name, in
    /// the same way as `sub_bins`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "sorted_opt"
    )]
    pub sub_provides: Option<HashMap<String, Vec<String>>>,
    /// `conflicts` of individual sub-packages, keyed by sub-package name, in
    /// the same way as `sub_bins`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "sorted_opt"
    )]
    pub sub_conflicts: Option<HashMap<String, Vec<String>>>,
    /// `backup` of individual sub-packages, keyed by sub-package name, in the
    /// same way as `sub_bins`, so each sub-package's manifest records only
    /// the configuration files it installs.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "sorted_opt"
    )]
    pub sub_backup: Option<HashMap<String, Vec<String>>>,
    /// `replaces` of individual sub-packages, keyed by sub-package name, in
    /// the same way as `sub_bins`. The packages listed here are moved to that
    /// sub-package, where those in `replaces` are moved to the package (its
    /// `main_subs`). An entry here comes before one in `replaces`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "sorted_opt"
    )]
    pub sub_replaces: Option<HashMap<String, Vec<String>>>,
    /// Whether `zoi package build` detects the shared libraries and
    /// pkg-config packages the package provides and needs (see
    /// [`crate::autodeps`]). Unset means yes; `false` turns it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_deps: Option<bool>,
    /// Patterns of detected provides to leave out (globs, or regular
    /// expressions starting with `^` or ending with `$`), like rpm's
    /// `%__provides_exclude`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides_exclude: Vec<String>,
    /// Patterns of detected requirements to leave out, like rpm's
    /// `%__requires_exclude`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_exclude: Vec<String>,
    /// What the published archive provides and needs, as its build
    /// detected it: filled in from the registry's index or the archive,
    /// never by a recipe (the parser clears it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_deps: Option<crate::autodeps::DetectedDeps>,
    /// `detected_deps` of each sub-package's archive, by sub-package name;
    /// [`Package::apply_sub_package`] narrows `detected_deps` to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_detected_deps:
        Option<BTreeMap<String, crate::autodeps::DetectedDeps>>,
    /// Custom metadata tags for the package.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Configuration for extension-type packages.
    #[serde(default)]
    pub extension: Option<ExtensionInfo>,
    /// Whether `zoi update` keeps previous versions of the package in the
    /// store for `zoi rollback`. `rollback = false` keeps none: once an
    /// upgrade is committed only the new version (and any version a
    /// sub-package that was not upgraded still uses) is kept. Unset, the
    /// global `rollback_enabled` setting decides.
    #[serde(default)]
    pub rollback: Option<bool>,
    /// Update notices or warnings for the package.
    #[serde(default)]
    pub updates: Option<Vec<UpdateInfo>>,
    /// What to tell the user after an install or an update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Messages>,
    /// Lifecycle hooks for installation, upgrade, and removal.
    #[serde(default)]
    pub hooks: Option<Hooks>,
    /// Background service configuration.
    #[serde(default)]
    pub service: Option<Service>,
    /// Files or directories that should be backed up during upgrades.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<Vec<String>>,
    /// Files that the system writes anew after the install, such as a
    /// database made from what other packages bring: paths as in `backup`,
    /// with `*` and `?`. They are installed and replaced like all others, but
    /// what is in them is not checked (see
    /// [`InstalledAttributes::regenerated`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regenerated: Vec<String>,
    /// `zoi package lint` checks this package waives, by keyword
    /// (`elf-no-fortify`, ...), with the reason in a comment next to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint_ignore: Option<Vec<String>>,
    /// Restricts installation to `ZoiOS` or non-ZoiOS systems.
    /// None (default): Works on both.
    /// Some(true): `ZoiOS` only.
    /// Some(false): Non-ZoiOS only.
    pub zoios: Option<bool>,
    /// `zoios` for individual sub-packages, used instead of `zoios` for that
    /// sub-package (see [`Package::apply_sub_package`]): `true`, `false`,
    /// or `"any"` (`None`) for one that works on every system. A `ZoiOS`-only
    /// split package can so ship a portable command line tool, while Zoi
    /// before `sub_zoios` keeps treating the whole package as `ZoiOS`-only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "sub_zoios_serde"
    )]
    pub sub_zoios: Option<BTreeMap<String, Option<bool>>>,
    /// Whether a system this is installed for cannot do without it. It is
    /// then only removed when someone insists, unless the system's
    /// `unprotected_packages` has it (see `zoi_uninstall::protected`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    /// `protected` for individual sub-packages, used instead of `protected`
    /// for that sub-package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_protected: Option<BTreeMap<String, bool>>,
    /// How a system other than `ZoiOS` can provide this (`ZoiOS`-only)
    /// package itself, so packages that depend on it install there without
    /// it: what to look for on the host, and what to tell the user when it
    /// is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<Compat>,
    /// `compat` for individual sub-packages (e.g. `gcc:libgcc`), used
    /// instead of `compat` for that sub-package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_compat: Option<BTreeMap<String, Compat>>,
    /// Whether the recipe defines a `compat(args)` function, a host check
    /// beyond what a `compat` table can say. Set by the parser, not the
    /// metadata block.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compat_fn: bool,
    /// Whether this install puts only the package's shared libraries into
    /// the private library directory (`lib/zoi-private`) for the programs
    /// that need them, because the host lacks them (see [`Compat::private`]).
    /// Set while planning an install, never by a recipe: the parser clears
    /// it. Serialized so an elevated install sees it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub install_private: bool,
    /// Whether this package allows bundling a ZSA source archive.
    /// If false (or if `no_zsa` is true), source archiving (`zoi package
    /// bundle`) is skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zsa: Option<bool>,
    /// Explicit flag to disable ZSA source archiving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_zsa: Option<bool>,
    /// Whether this package may be distributed as a prebuilt ZPA archive.
    /// If false (or if `no_zpa` is true), only the package file is
    /// distributed: `zoi package build` refuses to produce archives for it,
    /// installs always build it on the installing machine, and no `.zsa` is
    /// bundled either, since that would redistribute the fetched sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zpa: Option<bool>,
    /// Explicit flag to disable prebuilt ZPA archives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_zpa: Option<bool>,

    /// The estimated size of the package after installation (in bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_size: Option<u64>,
    /// The size of the package archive (in bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_size: Option<u64>,
    /// Sandbox security configuration for the package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxConfig>,
    /// Shell completion scripts provided by the package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completions: Option<Vec<ShellCompletion>>,
    /// Quiet configuration for package lifecycle functions (e.g. prepare,
    /// build, package, test).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet: Option<QuietOption>,
    /// Build-time stripping of debug information, and the optional `:debug`
    /// sub-package that ships it. When absent, ELF files are fully stripped
    /// and no debug sub-package is produced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<DebugConfig>,
    /// Changes to the compiler and linker flags (`CFLAGS`, `LDFLAGS`, ...)
    /// Zoi builds the package with, applied after the registry's: `false`
    /// builds without any. When absent, the defaults (as changed by the
    /// registry) are used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_flags: Option<BuildFlagsOption>,
    /// Whether `build()`, `package()` or `test()` download something, so that
    /// `zoi package build --offline-build` leaves them the network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_network: Option<bool>,
    /// Upstream files the build needs, fetched, verified and placed in the
    /// build directory before `prepare()` (see [`crate::source`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<crate::source::Source>
}

/// The categories a recipe's `categories` may name, as software centers
/// list them.
pub const PACKAGE_CATEGORIES: [&str; 9] = [
    "create",
    "media",
    "develop",
    "internet",
    "office",
    "games",
    "education",
    "system",
    "utilities"
];

/// A picture of a package's software.
///
/// Written in a recipe as `{ url = "https://...", caption = "..." }`, or as
/// the URL alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PackageScreenshot {
    /// Where the picture is.
    pub url: String,
    /// What it shows.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caption: String
}

impl<'de> Deserialize<'de> for PackageScreenshot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>
    {
        /// The accepted spellings.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            /// The URL alone.
            Url(String),
            /// The URL with a caption.
            Table {
                /// Where the picture is.
                url: String,
                /// What it shows.
                #[serde(default)]
                caption: String
            }
        }

        Ok(match Raw::deserialize(deserializer)? {
            Raw::Url(url) => Self {
                url,
                caption: String::new()
            },
            Raw::Table { url, caption } => Self { url, caption }
        })
    }
}

/// Name of the sub-package that carries split-off debug information.
pub const DEBUG_SUB_PACKAGE: &str = "debug";

/// How much of an ELF file's symbol and debug information is removed when a
/// package is built.
///
/// Declared in `pkg.lua` as `debug = { strip = "full" }`; `"debug"`, `"none"`
/// and the booleans `true` (same as `"full"`) and `false` (same as `"none"`)
/// are also accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StripMode {
    /// Strip as much as each file type allows: `--strip-all` for
    /// executables, `--strip-unneeded` for shared libraries and
    /// `--strip-debug` for static libraries and object files.
    #[default]
    Full,
    /// Only remove debug information and keep symbol tables, so profilers
    /// and backtraces still see function names.
    Debug,
    /// Leave every file untouched.
    None
}

impl<'de> Deserialize<'de> for StripMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>
    {
        /// The accepted spellings: a boolean or a level name.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            /// `true` (full) or `false` (none).
            Bool(bool),
            /// A level name such as `"full"`.
            Text(String)
        }

        match Raw::deserialize(deserializer)? {
            Raw::Bool(true) => Ok(Self::Full),
            Raw::Bool(false) => Ok(Self::None),
            Raw::Text(text) => match text.to_ascii_lowercase().as_str() {
                "full" | "all" => Ok(Self::Full),
                "debug" => Ok(Self::Debug),
                "none" | "off" => Ok(Self::None),
                other => Err(serde::de::Error::custom(format!(
                    "invalid debug.strip value '{other}': expected \"full\", \
                     \"debug\", \"none\" or a boolean"
                )))
            }
        }
    }
}

/// What a host system must have for it to provide a package itself
/// (`compat = { ... }` in the metadata block). Every listed library,
/// command and file must be present, and the version (when given) new
/// enough.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct Compat {
    /// Shared libraries by file name (e.g. `libc.so.6`), looked up in the
    /// host's library directories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub libs: Vec<String>,
    /// Commands that must be on `PATH`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// Absolute paths that must exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// A minimum version, read from the output of a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<CompatVersion>,
    /// The host package that provides it, per package manager (`dnf`,
    /// `apt`, `pacman`, ...). Only the host's own manager's entry is shown.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hints: BTreeMap<String, String>,
    /// A Zoi package to use instead on systems other than `ZoiOS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead: Option<String>,
    /// Whether, on a host that does not provide it, the package's shared
    /// libraries may be installed privately for the programs that depend on
    /// it (into `lib/zoi-private`, never the system's library directories),
    /// instead of the install failing. Only for library packages whose
    /// libraries can be loaded next to the host's own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool
}

/// A version a host must have, read from a command's output.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct CompatVersion {
    /// The command to run (through the shell), e.g. `ldd --version`.
    pub command: String,
    /// A regular expression whose first capture group is the version; by
    /// default the first `N.N[.N...]` in the output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    /// The lowest acceptable version, compared like package versions. Empty
    /// for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub min: String,
    /// A version requirement: comma-separated comparisons that must all
    /// hold, such as `">=1.9, <1.10"` (operators `>=`, `>`, `<=`, `<`, `=`
    /// and `!=`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req: Option<String>
}

/// A `ZoiOS`-only dependency the host system provided instead of Zoi, as
/// recorded in `zoi.lock` for the package that needed it.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct HostProvidedDep {
    /// `@repo/name` or `@repo/name:sub`.
    pub name: String,
    /// The `compat` table the host satisfied, kept so it can be checked
    /// again without the registry.
    #[serde(default)]
    pub compat: Compat
}

/// Debug-information handling for a package build (`debug = { ... }` in the
/// metadata block).
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct DebugConfig {
    /// How much to strip from ELF files in the staged package.
    #[serde(default)]
    pub strip: StripMode,
    /// Whether to split the removed debug information into a separate
    /// `<name>:debug` sub-package, laid out under
    /// `/usr/lib/debug/.build-id/` where debuggers look for it.
    #[serde(default)]
    pub sub_package: bool,
    /// Glob patterns of staged files never to strip. A pattern matches the
    /// path inside its root (`usr/lib/firmware/**` for
    /// `${usrroot}/usr/lib/firmware/...`) or the full placeholder path
    /// (`${pkgstore}/lib/**`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>
}

/// The compiler and linker flags of package builds, as a registry
/// (`build_flags` in `repo.yaml`) or a recipe (`build_flags` in its
/// metadata) changes them.
///
/// Written as `false` (no flags at all: the defaults and the changes before
/// this one are dropped), `true` (the same as leaving it out) or a table of
/// changes ([`BuildFlagsConfig`]).
#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum BuildFlagsOption {
    /// `true` keeps the flags as they are, `false` drops them all.
    Enabled(bool),
    /// Changes to some of the flags.
    Config(Box<BuildFlagsConfig>)
}

impl<'de> Deserialize<'de> for BuildFlagsOption {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        /// Reads a boolean or a table, reporting what is wrong in the table
        /// (an untagged enum only says that nothing matched).
        struct OptionVisitor;

        impl<'de> serde::de::Visitor<'de> for OptionVisitor {
            type Value = BuildFlagsOption;

            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>
            ) -> std::fmt::Result {
                f.write_str("a boolean or a table of build flags")
            }

            fn visit_bool<E: serde::de::Error>(
                self,
                value: bool
            ) -> Result<Self::Value, E> {
                Ok(BuildFlagsOption::Enabled(value))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A
            ) -> Result<Self::Value, A::Error> {
                BuildFlagsConfig::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map)
                )
                .map(|config| BuildFlagsOption::Config(Box::new(config)))
            }
        }

        deserializer.deserialize_any(OptionVisitor)
    }
}

/// Changes to the build flags: for every platform, then for some
/// (`platforms`).
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BuildFlagsConfig {
    /// `CFLAGS`, the C compiler's flags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cflags: Option<FlagValue>,
    /// `CXXFLAGS`, the C++ compiler's flags. They start as the final
    /// `CFLAGS` plus the C++-only defaults, so a change to `cflags` applies
    /// to C++ too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cxxflags: Option<FlagValue>,
    /// `LDFLAGS`, the linker's flags (as passed to the compiler driver).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ldflags: Option<FlagValue>,
    /// `RUSTFLAGS`, the flags cargo passes to rustc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustflags: Option<FlagValue>,
    /// `MAKEFLAGS`, the flags of make (unset by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makeflags: Option<FlagValue>,
    /// Changes for some platforms only, applied after the ones above. Keyed
    /// by operating system (`linux`, `macos`) or platform (`linux-arm64`);
    /// when both match, the operating system's apply first.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub platforms: BTreeMap<String, BuildFlagSet>
}

impl BuildFlagsConfig {
    /// The changes that apply to every platform.
    #[must_use]
    pub fn common(&self) -> BuildFlagSet {
        BuildFlagSet {
            cflags: self.cflags.clone(),
            cxxflags: self.cxxflags.clone(),
            ldflags: self.ldflags.clone(),
            rustflags: self.rustflags.clone(),
            makeflags: self.makeflags.clone()
        }
    }
}

/// Changes to the build flags of one platform (an entry of
/// [`BuildFlagsConfig::platforms`]).
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BuildFlagSet {
    /// `CFLAGS`, the C compiler's flags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cflags: Option<FlagValue>,
    /// `CXXFLAGS`, the C++ compiler's flags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cxxflags: Option<FlagValue>,
    /// `LDFLAGS`, the linker's flags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ldflags: Option<FlagValue>,
    /// `RUSTFLAGS`, the flags cargo passes to rustc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustflags: Option<FlagValue>,
    /// `MAKEFLAGS`, the flags of make.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makeflags: Option<FlagValue>
}

/// A change to one build flags variable: a string replaces it, a table
/// edits it ([`FlagEdit`]).
#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum FlagValue {
    /// The variable's new value (`""` empties it).
    Replace(String),
    /// Flags to remove and add.
    Edit(FlagEdit)
}

impl<'de> Deserialize<'de> for FlagValue {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        /// Reads a string or a table, reporting what is wrong in the table.
        struct ValueVisitor;

        impl<'de> serde::de::Visitor<'de> for ValueVisitor {
            type Value = FlagValue;

            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>
            ) -> std::fmt::Result {
                f.write_str(
                    "a string of flags or a table with set, remove and append"
                )
            }

            fn visit_str<E: serde::de::Error>(
                self,
                value: &str
            ) -> Result<Self::Value, E> {
                Ok(FlagValue::Replace(value.to_string()))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A
            ) -> Result<Self::Value, A::Error> {
                FlagEdit::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map)
                )
                .map(FlagValue::Edit)
            }
        }

        deserializer.deserialize_any(ValueVisitor)
    }
}

/// An edit of a build flags variable, applied in field order: `set`, then
/// `remove`, then `append`.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FlagEdit {
    /// Replaces the variable first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    /// Flags to take out, each matched as a whole word (`-fcf-protection`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
    /// Flags to add at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<String>
}

/// Specifies quiet options for package lifecycle functions.
///
/// Can be specified in `pkg.lua` as:
/// - A boolean: `quiet = true`
/// - A list of function names: `quiet = { "prepare", "build" }`
/// - A map of function names to booleans: `quiet = { build = true, prepare =
///   false }`
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum QuietOption {
    /// Silence all lifecycle functions.
    Boolean(bool),
    /// List of lifecycle function names to silence (e.g. `["prepare",
    /// "build"]`).
    List(Vec<String>),
    /// Map of lifecycle function names to booleans.
    Map(#[serde(serialize_with = "sorted")] HashMap<String, bool>)
}

impl QuietOption {
    /// Checks whether a given lifecycle stage should run quietly.
    pub fn is_quiet(&self, stage: &str) -> bool {
        match self {
            Self::Boolean(b) => *b,
            Self::List(list) => {
                list.iter().any(|s| s.eq_ignore_ascii_case(stage))
            }
            Self::Map(map) => map.get(stage).copied().unwrap_or(false)
        }
    }
}

/// Reads and writes [`Package::sub_zoios`]: each value is `true`, `false` or
/// `"any"` (every system, `None`).
mod sub_zoios_serde {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    /// One sub-package's value as written in a recipe or manifest.
    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Value {
        /// `ZoiOS` only (`true`) or other systems only (`false`).
        Only(bool),
        /// `"any"`: every system.
        Any(String)
    }

    /// The word for a sub-package that works on every system.
    const ANY: &str = "any";

    /// Writes the values, `None` as `"any"`.
    #[allow(clippy::ref_option)] // serde's `with` passes `&Option<_>`.
    pub(super) fn serialize<S: Serializer>(
        map: &Option<BTreeMap<String, Option<bool>>>,
        serializer: S
    ) -> Result<S::Ok, S::Error> {
        map.as_ref()
            .map(|map| {
                map.iter()
                    .map(|(sub, zoios)| {
                        let value = zoios.map_or_else(
                            || Value::Any(ANY.to_string()),
                            Value::Only
                        );
                        (sub.clone(), value)
                    })
                    .collect::<BTreeMap<_, _>>()
            })
            .serialize(serializer)
    }

    /// Reads the values; a string other than `"any"` is an error.
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D
    ) -> Result<Option<BTreeMap<String, Option<bool>>>, D::Error> {
        let Some(map) =
            Option::<BTreeMap<String, Value>>::deserialize(deserializer)?
        else {
            return Ok(None);
        };
        map.into_iter()
            .map(|(sub, value)| match value {
                Value::Only(only) => Ok((sub, Some(only))),
                Value::Any(word) if word == ANY => Ok((sub, None)),
                Value::Any(word) => Err(serde::de::Error::custom(format!(
                    "sub_zoios.{sub}: expected true, false or \"any\", got \
                     \"{word}\""
                )))
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }
}

impl Package {
    /// The sub-package `sub` stands for: `sub` itself, or for a split
    /// package requested without one, its first `main_subs` entry (or
    /// `main`), the archive such a request installs.
    #[must_use]
    pub fn effective_sub_package<'a>(
        &'a self,
        sub: Option<&'a str>
    ) -> Option<&'a str> {
        sub.filter(|s| !s.is_empty()).or_else(|| {
            self.sub_packages
                .as_ref()
                .is_some_and(|subs| !subs.is_empty())
                .then(|| {
                    self.main_subs
                        .as_ref()
                        .and_then(|m| m.first().map(String::as_str))
                        .unwrap_or("main")
                })
        })
    }

    /// The scopes sub-package `sub` may be installed in: its `sub_scopes`
    /// entry, or else the package's `scopes` (`None`: every scope).
    #[must_use]
    pub fn scopes_for(&self, sub: Option<&str>) -> Option<&Vec<Scope>> {
        sub.and_then(|sub| self.sub_scopes.as_ref()?.get(sub))
            .or(self.scopes.as_ref())
    }

    /// Whether the system cannot do without sub-package `sub` (see
    /// [`Package::effective_sub_package`]): its `sub_protected` entry, or
    /// else the package's `protected`.
    #[must_use]
    pub fn is_protected(&self, sub: Option<&str>) -> bool {
        self.effective_sub_package(sub)
            .and_then(|sub| self.sub_protected.as_ref()?.get(sub).copied())
            .unwrap_or(self.protected)
    }

    /// The `replaces` entries of sub-package `sub` (see
    /// [`Package::effective_sub_package`]): those of its `sub_replaces`, then
    /// the package's `replaces` for the packages that it does not name.
    ///
    /// Both count: a split package that was renamed can have taken in another
    /// one as a sub-package before.
    #[must_use]
    pub fn replaces_for(&self, sub: Option<&str>) -> Vec<String> {
        let id = |entry: &String| {
            crate::dependency::parse_dependency_string(entry.trim(), |m| {
                m == "zoi"
            })
            .map_or_else(|_| entry.clone(), |dep| dep.package.to_string())
        };
        let mut entries = self
            .effective_sub_package(sub)
            .and_then(|sub| self.sub_replaces.as_ref()?.get(sub))
            .cloned()
            .unwrap_or_default();
        let named: Vec<String> = entries.iter().map(id).collect();
        entries.extend(
            self.replaces
                .iter()
                .flatten()
                .filter(|entry| !named.contains(&id(entry)))
                .cloned()
        );
        entries
    }

    /// Narrows `bins`, `provides`, `conflicts`, `backup`, `replaces`, `zoios`
    /// and `scopes` to sub-package `sub` (see
    /// [`Package::effective_sub_package`]) where `sub_bins`, `sub_provides`,
    /// `sub_conflicts`, `sub_backup`, `sub_replaces`, `sub_zoios`,
    /// `sub_scopes` or `sub_protected` declare its own; otherwise they stay
    /// the package-wide values.
    pub fn apply_sub_package(&mut self, sub: Option<&str>) {
        let Some(sub) = self.effective_sub_package(sub).map(str::to_string)
        else {
            return;
        };
        if let Some(zoios) = self.sub_zoios.as_ref().and_then(|m| m.get(&sub)) {
            self.zoios = *zoios;
        }
        self.protected = self.is_protected(Some(&sub));
        if let Some(scopes) = self.scopes_for(Some(&sub)).cloned() {
            self.scopes = Some(scopes);
        }
        if let Some(bins) = self.sub_bins.as_ref().and_then(|m| m.get(&sub)) {
            self.bins = Some(bins.clone());
        }
        if let Some(provides) =
            self.sub_provides.as_ref().and_then(|m| m.get(&sub))
        {
            self.provides = Some(provides.clone());
        }
        if let Some(conflicts) =
            self.sub_conflicts.as_ref().and_then(|m| m.get(&sub))
        {
            self.conflicts = Some(conflicts.clone());
        }
        if let Some(backup) = self.sub_backup.as_ref().and_then(|m| m.get(&sub))
        {
            self.backup = Some(backup.clone());
        }
        if self
            .sub_replaces
            .as_ref()
            .is_some_and(|m| m.contains_key(&sub))
        {
            self.replaces = Some(self.replaces_for(Some(&sub)));
        }
        // Each sub-package has its own archive, so its own detected
        // dependencies, or none known.
        if let Some(subs) = &self.sub_detected_deps {
            self.detected_deps = subs.get(&sub).cloned();
        }
    }

    /// Returns true if ZSA source archiving is disabled for this package,
    /// either explicitly or because the package is only distributed as its
    /// package file (see [`Self::is_zpa_disabled`]).
    pub fn is_zsa_disabled(&self) -> bool {
        self.zsa == Some(false)
            || self.no_zsa == Some(true)
            || self.is_zpa_disabled()
    }

    /// Returns true if prebuilt ZPA archives are disabled for this package:
    /// only its package file is distributed, and every installation builds
    /// it locally.
    pub fn is_zpa_disabled(&self) -> bool {
        self.zpa == Some(false) || self.no_zpa == Some(true)
    }

    /// Returns true if the specified lifecycle stage should be run quietly.
    pub fn is_stage_quiet(&self, stage: &str, cli_quiet: bool) -> bool {
        cli_quiet || self.quiet.as_ref().is_some_and(|q| q.is_quiet(stage))
    }
}

/// A list of commands to run, either as a simple list or mapped by platform.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum PlatformOrStringVec {
    /// A simple list of commands.
    StringVec(Vec<String>),
    /// Commands mapped by platform.
    Platform(#[serde(serialize_with = "sorted")] HashMap<String, Vec<String>>)
}

/// Lifecycle hooks that run during package installation, upgrade, or removal.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct Hooks {
    /// Commands to run before installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_install: Option<PlatformOrStringVec>,
    /// Commands to run after installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_install: Option<PlatformOrStringVec>,
    /// Commands to run before upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_upgrade: Option<PlatformOrStringVec>,
    /// Commands to run after upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_upgrade: Option<PlatformOrStringVec>,
    /// Commands to run before removal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_remove: Option<PlatformOrStringVec>,
    /// Commands to run after removal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_remove: Option<PlatformOrStringVec>,
    /// Whether they get the network. Without it they have none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
    /// Whether they get the `/tmp` of the system. Without it they have one of
    /// their own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared_tmp: bool
}

/// Information about a package maintainer.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[allow(dead_code)]
pub struct Maintainer {
    /// The name of the maintainer.
    pub name: String,
    /// The email address of the maintainer.
    pub email: String,
    /// The website of the maintainer.
    pub website: Option<String>
}

/// Information about a software author.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[allow(dead_code)]
pub struct Author {
    /// The name of the author.
    pub name: String,
    /// The email address of the author.
    pub email: Option<String>,
    /// The website of the author.
    pub website: Option<String>
}

/// A group of optional dependencies.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub struct DependencyOptionGroup {
    /// The name of the option group.
    pub name: String,
    /// A description of the option group.
    pub desc: String,
    /// Whether all dependencies in the group should be installed if the group
    /// is selected.
    #[serde(default)]
    pub all: bool,
    /// The list of dependencies in the group.
    pub depends: Vec<String>
}

/// A group of dependencies, which can be simple or complex.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum DependencyGroup {
    /// A simple list of dependencies.
    Simple(Vec<String>),
    /// A complex group with required, optional, and sub-package dependencies.
    Complex(ComplexDependencyGroup)
}

impl DependencyGroup {
    /// Returns the required dependencies.
    pub fn required(&self) -> &[String] {
        match self {
            DependencyGroup::Simple(deps) => deps.as_slice(),
            DependencyGroup::Complex(group) => group.required.as_slice()
        }
    }

    /// Returns the optional dependency groups.
    pub fn options(&self) -> &[DependencyOptionGroup] {
        match self {
            DependencyGroup::Simple(_) => &[],
            DependencyGroup::Complex(group) => group.options.as_slice()
        }
    }

    /// Returns the individual optional dependencies.
    pub fn optional(&self) -> &[String] {
        match self {
            DependencyGroup::Simple(_) => &[],
            DependencyGroup::Complex(group) => group.optional.as_slice()
        }
    }

    /// Returns the recommended (weak) dependencies.
    pub fn recommends(&self) -> &[String] {
        match self {
            DependencyGroup::Simple(_) => &[],
            DependencyGroup::Complex(group) => group.recommends.as_slice()
        }
    }

    /// Returns the packages this group's package supplements.
    pub fn supplements(&self) -> &[String] {
        match self {
            DependencyGroup::Simple(_) => &[],
            DependencyGroup::Complex(group) => group.supplements.as_slice()
        }
    }

    /// The recommended dependencies for `sub_package`: the group's own,
    /// then the sub-package's.
    pub fn resolve_recommends(&self, sub_package: Option<&str>) -> Vec<String> {
        let mut result = self.recommends().to_vec();
        if let DependencyGroup::Complex(group) = self
            && let Some(sub) = sub_package
            && let Some(sub_group) =
                group.sub_packages.as_ref().and_then(|m| m.get(sub))
        {
            for dep in sub_group.recommends() {
                if !result.contains(dep) {
                    result.push(dep.clone());
                }
            }
        }
        result
    }

    /// What `sub_package` supplements: the group's own entries, then the
    /// sub-package's.
    pub fn resolve_supplements(
        &self,
        sub_package: Option<&str>
    ) -> Vec<String> {
        let mut result = self.supplements().to_vec();
        if let DependencyGroup::Complex(group) = self
            && let Some(sub) = sub_package
            && let Some(sub_group) =
                group.sub_packages.as_ref().and_then(|m| m.get(sub))
        {
            for dep in sub_group.supplements() {
                if !result.contains(dep) {
                    result.push(dep.clone());
                }
            }
        }
        result
    }

    /// Returns a cloned list of required dependencies.
    pub fn get_required_simple(&self) -> Vec<String> {
        match self {
            DependencyGroup::Simple(deps) => deps.clone(),
            DependencyGroup::Complex(group) => group.required.clone()
        }
    }

    /// Returns a cloned list of optional dependency groups.
    pub fn get_required_options(&self) -> Vec<DependencyOptionGroup> {
        match self {
            DependencyGroup::Simple(_) => Vec::new(),
            DependencyGroup::Complex(group) => group.options.clone()
        }
    }

    /// Returns a reference to the individual optional dependencies.
    pub fn get_optional(&self) -> &Vec<String> {
        match self {
            DependencyGroup::Simple(_) => {
                static EMPTY_VEC: Vec<String> = Vec::new();
                &EMPTY_VEC
            }
            DependencyGroup::Complex(group) => &group.optional
        }
    }

    /// Resolves the dependencies based on chosen options and optional packages.
    pub fn resolve(
        &self,
        chosen_options: &[String],
        chosen_optionals: &[String],
        sub_package: Option<&str>,
        all_optional: bool
    ) -> Vec<String> {
        let mut result = Vec::new();
        match self {
            DependencyGroup::Simple(deps) => {
                result.extend(deps.clone());
            }
            DependencyGroup::Complex(group) => {
                result.extend(group.required.clone());

                for opt_group in &group.options {
                    for dep in &opt_group.depends {
                        if chosen_options.contains(dep) {
                            result.push(dep.clone());
                        }
                    }
                }

                for opt in &group.optional {
                    if all_optional || chosen_optionals.contains(opt) {
                        result.push(opt.clone());
                    }
                }

                if let Some(sub) = sub_package
                    && let Some(sub_map) = &group.sub_packages
                    && let Some(sub_group) = sub_map.get(sub)
                {
                    result.extend(sub_group.resolve(
                        chosen_options,
                        chosen_optionals,
                        None,
                        all_optional
                    ));
                }
            }
        }
        result
    }
}

/// A complex dependency group with various types of dependencies.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct ComplexDependencyGroup {
    /// Required dependencies.
    #[serde(default)]
    pub required: Vec<String>,
    /// Optional dependency groups.
    #[serde(default)]
    pub options: Vec<DependencyOptionGroup>,
    /// Optional individual dependencies.
    #[serde(default)]
    pub optional: Vec<String>,
    /// Weak dependencies: installed with the package by default (not with
    /// `--no-recommends`), and left out, without failing, when they cannot
    /// be installed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommends: Vec<String>,
    /// Reverse weak dependencies: this package is installed (as if
    /// recommended) whenever a transaction includes a package one of these
    /// entries names, such as a language pack for a desktop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supplements: Vec<String>,
    /// Sub-package specific dependencies.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "sorted_opt"
    )]
    pub sub_packages: Option<HashMap<String, DependencyGroup>>
}

/// Build dependencies categorized by build type.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct TypedBuildDependencies {
    /// Build dependencies for each build type.
    #[serde(serialize_with = "sorted")]
    pub types: HashMap<String, DependencyGroup>
}

/// Represents build dependencies, which can be typed, a single group, or a
/// list of per-type entries.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum BuildDependencies {
    /// Build dependencies categorized by type.
    Typed(TypedBuildDependencies),
    /// A single group of build dependencies.
    Group(DependencyGroup),
    /// A list of per-type entries, each pairing a build type with its
    /// packages. This is the form used by published registry indexes.
    /// It must stay last so an empty list keeps matching `Group`.
    List(Vec<BuildDependencyV2>)
}

/// Defines the dependencies of a package, including runtime, build, and test.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Dependencies {
    /// Runtime dependencies.
    #[serde(default)]
    pub runtime: Option<DependencyGroup>,
    /// Build-time dependencies.
    #[serde(default)]
    pub build: Option<BuildDependencies>,
    /// Test-time dependencies.
    #[serde(default)]
    pub test: Option<DependencyGroup>
}

impl Dependencies {
    /// Resolves all dependency types based on user choices and build type.
    pub fn resolve(
        &self,
        chosen_options: &[String],
        chosen_optionals: &[String],
        sub_package: Option<&str>,
        all_optional: bool,
        build_type: Option<&str>
    ) -> DependenciesV2 {
        let runtime = self
            .runtime
            .as_ref()
            .map(|g| {
                g.resolve(
                    chosen_options,
                    chosen_optionals,
                    sub_package,
                    all_optional
                )
            })
            .unwrap_or_default();

        let mut build = Vec::new();
        if let Some(b) = &self.build {
            match b {
                BuildDependencies::Group(g) => {
                    let packages = g.resolve(
                        chosen_options,
                        chosen_optionals,
                        sub_package,
                        all_optional
                    );
                    build.push(BuildDependencyV2 {
                        build_type: "source".to_string(),
                        packages
                    });
                }
                BuildDependencies::Typed(t) => {
                    for (bt, g) in &t.types {
                        if build_type.is_none() || build_type == Some(bt) {
                            let packages = g.resolve(
                                chosen_options,
                                chosen_optionals,
                                sub_package,
                                all_optional
                            );
                            build.push(BuildDependencyV2 {
                                build_type: bt.clone(),
                                packages
                            });
                        }
                    }
                }
                BuildDependencies::List(l) => {
                    for entry in l {
                        if build_type.is_none()
                            || build_type == Some(entry.build_type.as_str())
                        {
                            build.push(BuildDependencyV2 {
                                build_type: entry.build_type.clone(),
                                packages: entry.packages.clone()
                            });
                        }
                    }
                }
            }
        }

        let test = self
            .test
            .as_ref()
            .map(|g| {
                g.resolve(
                    chosen_options,
                    chosen_optionals,
                    sub_package,
                    all_optional
                )
            })
            .unwrap_or_default();

        DependenciesV2 {
            runtime,
            build,
            test
        }
    }
}

/// Converts a `Dependencies` struct to a `DependenciesV2` struct.
pub fn to_dependencies_v2(deps: Dependencies) -> DependenciesV2 {
    let mut runtime = Vec::new();
    if let Some(r) = deps.runtime {
        runtime = match r {
            DependencyGroup::Simple(d) => d,
            DependencyGroup::Complex(c) => {
                let mut all = c.required;
                all.extend(c.optional);
                for opt in c.options {
                    all.extend(opt.depends);
                }
                all
            }
        };
    }

    let mut build = Vec::new();
    if let Some(b) = deps.build {
        match b {
            BuildDependencies::Group(g) => {
                let packages = match g {
                    DependencyGroup::Simple(d) => d,
                    DependencyGroup::Complex(c) => {
                        let mut all = c.required;
                        all.extend(c.optional);
                        for opt in c.options {
                            all.extend(opt.depends);
                        }
                        all
                    }
                };
                build.push(BuildDependencyV2 {
                    build_type: "source".to_string(),
                    packages
                });
            }
            BuildDependencies::Typed(t) => {
                for (bt, g) in t.types {
                    let packages = match g {
                        DependencyGroup::Simple(d) => d,
                        DependencyGroup::Complex(c) => {
                            let mut all = c.required;
                            all.extend(c.optional);
                            for opt in c.options {
                                all.extend(opt.depends);
                            }
                            all
                        }
                    };
                    build.push(BuildDependencyV2 {
                        build_type: bt,
                        packages
                    });
                }
            }
            BuildDependencies::List(l) => {
                for entry in l {
                    build.push(BuildDependencyV2 {
                        build_type: entry.build_type,
                        packages: entry.packages
                    });
                }
            }
        }
    }

    let mut test = Vec::new();
    if let Some(t) = deps.test {
        test = match t {
            DependencyGroup::Simple(d) => d,
            DependencyGroup::Complex(c) => {
                let mut all = c.required;
                all.extend(c.optional);
                for opt in c.options {
                    all.extend(opt.depends);
                }
                all
            }
        };
    }

    DependenciesV2 {
        runtime,
        build,
        test
    }
}

/// The reason for a package installation.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone)]
pub enum InstallReason {
    /// The user explicitly requested to install this package.
    Direct,
    /// The package was installed as a dependency of another package.
    Dependency {
        /// The name of the package that depends on this one.
        parent: String
    }
}

/// Configuration for sandboxing a package's execution.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct SandboxConfig {
    /// Whether sandboxing is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// Whether network access is allowed within the sandbox.
    #[serde(default)]
    pub network: bool,
    /// Whether access to system files is allowed.
    #[serde(default)]
    pub system: bool,
    /// Whether access to the current working directory is allowed.
    #[serde(default)]
    pub cwd: bool,
    /// Whether it runs programs of another architecture, such as 32-bit ones
    /// on a 64-bit machine. The system call filter would kill those, so
    /// there is none.
    #[serde(default)]
    pub multiarch: bool,
    /// Whether debuggers and profilers work: the system call filter allows
    /// `ptrace`, `perf_event_open` and reading other processes' memory.
    #[serde(default)]
    pub devel: bool,
    /// Whether it can show windows on the Wayland display.
    #[serde(default)]
    pub wayland: bool,
    /// Whether it can show windows on the X11 display. It can then also see
    /// what other programs show there, and what is typed into them.
    #[serde(default)]
    pub x11: bool,
    /// Whether it can play and record sound.
    #[serde(default)]
    pub audio: bool,
    /// Whether it can use the graphics card.
    #[serde(default)]
    pub gpu: bool,
    /// The services of the user's session it can use over D-Bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbus: Option<DbusAccess>,
    /// Paths allowed for reading.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    /// Paths allowed for writing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
    /// Environment variables allowed within the sandbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>
}

/// The names on the session's D-Bus a sandboxed program can use. One that
/// ends in `.*` stands for all below it.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct DbusAccess {
    /// Services it can call, such as `org.freedesktop.Notifications`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub talk: Vec<String>,
    /// Names it can take for itself, so that others can call it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own: Vec<String>
}

/// Configuration for Continuous Integration (CI) runners.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct CiConfig {
    /// Tags for selecting appropriate CI runners.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "sorted_opt"
    )]
    pub tags: Option<HashMap<String, String>>,
    /// How long a build job may run, in GitLab's duration syntax (`4h`,
    /// `90m`), for packages that take longer than the pipeline's default.
    /// The runner's own maximum still applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>
}

/// Who may do what with an installed file or directory.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct FileAttributes {
    /// The permission bits, with set-user-ID and the like. `None` where
    /// there are none (Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// The user it belongs to, `root` without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The group it belongs to, `root` without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The file capabilities (see [`crate::capabilities`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<String>
}

impl FileAttributes {
    /// Those of a file nothing is recorded for: most are like that.
    #[must_use]
    pub fn plain() -> Self {
        Self {
            mode: Some(0o644),
            ..Self::default()
        }
    }
}

/// What an install gave its files besides their content, by the path
/// [`InstallManifest::installed_files`] has. Compared by `zoi package
/// verify` and put back by `zoi package restore`.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct InstalledAttributes {
    /// Whether root gave the files to their owners. Otherwise they belong
    /// to whoever installed them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owned: bool,
    /// Where each symbolic link leads.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, String>,
    /// The directories the package has for itself. Shared ones, such as
    /// `/usr/bin`, are not here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dirs: BTreeMap<String, FileAttributes>,
    /// The other directories that were made for files of packages, this one's
    /// among them. They go with the last package that has something there.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub parents: BTreeSet<String>,
    /// The files that are not [`FileAttributes::plain`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, FileAttributes>,
    /// The files and directories that did not get what they should have, as
    /// their owner is not there or the file system cannot keep it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset: Vec<String>,
    /// The files that the system writes anew ([`Package::regenerated`]): they
    /// have to be there, but may have other content, another mode or owner.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub regenerated: BTreeSet<String>
}

/// The archive a package was installed from.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct InstalledArchive {
    /// Its digest (`sha512-<hex>`): the published one, if the registry
    /// publishes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The fingerprints of the trusted keys whose signature on it was good.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signers: Vec<String>
}

impl InstalledArchive {
    /// Records it in `manifest`, for a package that has files.
    pub fn record_in(&self, manifest: &mut InstallManifest) {
        manifest.signature_verified = !self.signers.is_empty();
        manifest.archive = self.digest.is_some().then(|| self.clone());
    }
}

/// The record of an actual package installation on disk.
///
/// Unlike the `Package` blueprint, the `InstallManifest` is the "Source of
/// Truth" for what is currently installed. It is stored in `manifest.json`
/// inside the package's version directory in the Zoi store.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct InstallManifest {
    /// Name of the installed package.
    pub name: String,
    /// Exact version installed.
    pub version: String,
    /// Forced version precedence.
    #[serde(default)]
    pub epoch: u32,
    /// Revision of the package definition used for this install.
    #[serde(default = "default_revision")]
    pub revision: String,
    /// For split packages, the name of the installed sub-package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_package: Option<String>,
    /// Repository tier the package came from.
    pub repo: String,
    /// Trust level of the repository (official, community, etc.).
    #[serde(default)]
    pub repo_type: String,
    /// Registry handle the package was installed from.
    pub registry_handle: String,
    /// Category of the installed package.
    pub package_type: PackageType,
    /// Short summary.
    #[serde(default)]
    pub description: String,
    /// Whether the user installed this directly or if it's a dependency.
    pub reason: InstallReason,
    /// The scope where this package was installed.
    pub scope: Scope,
    /// List of linked binary names.
    pub bins: Option<Vec<String>>,
    /// Alternative implementations this package registered.
    ///
    /// Recorded at install time so the alternatives state can be rebuilt from
    /// the manifest alone. Rebuilding matters because it makes registration a
    /// reconciliation rather than an incremental update, so install, upgrade
    /// and uninstall all converge on the same correct state no matter
    /// which order things happened in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternatives: Option<Vec<AlternativeEntry>>,
    /// List of packages this package conflicts with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<Vec<String>>,
    /// List of packages this package replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<Vec<String>>,
    /// List of virtual packages this package provides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provides: Option<Vec<String>>,
    /// The shared libraries and pkg-config packages the installed build
    /// provides and needs, as detected when it was built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_deps: Option<crate::autodeps::DetectedDeps>,
    /// List of files to backup during upgrades.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<Vec<String>>,
    /// List of names of packages that were installed as dependencies.
    #[serde(default)]
    pub installed_dependencies: Vec<String>,
    /// What this package only recommends: the entries of its recipe, whether
    /// they were installed or not, and those of
    /// [`InstallManifest::installed_dependencies`] that were brought in by
    /// them or as a supplement. It works without these, and an update does
    /// not bring one back that was removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommended: Vec<String>,
    /// Whether its recipe says that the system cannot do without it (see
    /// [`Package::protected`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    /// Resolved dependencies at the time of installation.
    #[serde(default)]
    pub dependencies_v2: Option<DependenciesV2>,
    /// Dependency options chosen by the user.
    #[serde(default)]
    pub chosen_options: Vec<String>,
    /// Optional dependencies chosen by the user.
    #[serde(default)]
    pub chosen_optionals: Vec<String>,
    /// The method used to install the package (e.g. "source", "prebuilt").
    #[serde(default)]
    pub install_method: Option<String>,
    /// The platform for which the package was installed.
    #[serde(default)]
    pub platform: String,
    /// Background service configuration for this package.
    #[serde(default)]
    pub service: Option<Service>,
    /// List of all files installed by this package.
    #[serde(default)]
    pub installed_files: Shared<Vec<String>>,
    /// Per-file SHA-256 digests recorded at install time, mapping the
    /// manifest placeholder path (or absolute path for `${createpkgdir}`)
    /// to its `sha256-<hex>` digest. Used by `zoi package verify` to detect
    /// post-install drift. Older manifests without this field are reported
    /// as "unverified" instead of failing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_digests: Option<Shared<BTreeMap<String, String>>>,
    /// Whether the archive this was installed from carried a signature that
    /// verified against the registry's trusted keys. Global hooks bundled by
    /// such a package run without a trust prompt. Older manifests read as
    /// `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signature_verified: bool,
    /// The archive it was installed from. `None` for a package without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<InstalledArchive>,
    /// The modes, owners and links of the files. `None` for a package
    /// without files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes: Option<InstalledAttributes>,
    /// The total size of all installed files in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_size: Option<u64>,
    /// Sandboxing configuration used for this installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxConfig>,
    /// Shell completion scripts installed by this package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completions: Option<Vec<ShellCompletion>>
}

/// Represents a single operation within a transaction.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub enum TransactionOperation {
    /// Installing a new package.
    Install {
        /// The manifest of the package to be installed.
        manifest: Box<InstallManifest>
    },
    /// Uninstalling an existing package.
    Uninstall {
        /// The manifest of the package to be uninstalled.
        manifest: Box<InstallManifest>
    },
    /// Upgrading an existing package to a new version.
    Upgrade {
        /// The manifest of the currently installed version.
        old_manifest: Box<InstallManifest>,
        /// The manifest of the version to be installed.
        new_manifest: Box<InstallManifest>
    }
}

/// A transaction containing a set of operations to be performed atomically.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Transaction {
    /// The unique identifier for the transaction.
    pub id: String,
    /// The time when the transaction was started.
    pub start_time: String,
    /// The directory it was started in: that of the project whose packages
    /// it changes, if it changes any in project scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// The command that started it, without what may be secret, and who ran
    /// that. `None` when it was not recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<crate::invocation::Invocation>,
    /// When it was finished. `None` while it is not, and when it was not
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
    /// The list of operations to be performed in this transaction.
    pub operations: Vec<TransactionOperation>,
    /// Package operations started but not finished: written before a
    /// package is installed, upgraded or removed, and cleared once its
    /// operation is recorded. Left in the log of a transaction that was
    /// interrupted, so recovery knows which package was half done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<PendingOperation>,
    /// Whether every package operation was done, and on the disk: only the
    /// steps after them (hooks, boot files) can be missing. One interrupted
    /// then is finished, not undone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_place: bool,
    /// Steps after the packages that failed and leave the transaction
    /// incomplete: the kernel pipeline (initramfs, unified kernel images,
    /// boot entries) could not regenerate the boot files. The packages are
    /// in place, but the machine may not boot them; rolling the
    /// transaction back restores the previous kernels and regenerates
    /// their boot files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_steps: Vec<String>
}

/// A package operation a transaction started and has not finished.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PendingOperation {
    /// `install`, `upgrade` or `remove`.
    pub action: String,
    /// The package, as shown to people (`@core/foo:dev 1.2-1`).
    pub label: String,
    /// The store directory of the build being installed (for `remove`, the
    /// one being removed).
    pub store_dir: String,
    /// The sub-package, whose manifest in `store_dir` marks the operation
    /// as complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_package: Option<String>,
    /// The full version of the build that is replaced, if one was installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// Whether that build is the package in one piece, from before the
    /// sub-package was split off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub previous_whole: bool,
    /// The manifest of the package that is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<Box<InstallManifest>>
}

impl PartialEq for PendingOperation {
    /// Whether both are the same work on the same package.
    fn eq(&self, other: &Self) -> bool {
        self.action == other.action
            && self.label == other.label
            && self.store_dir == other.store_dir
            && self.sub_package == other.sub_package
    }
}

impl Eq for PendingOperation {}

/// Helper function for serde to skip serializing empty authorities.
fn skip_authorities(a: &Option<Vec<String>>) -> bool {
    a.as_ref().is_none_or(std::vec::Vec::is_empty)
}

/// Configuration for a package registry.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
pub struct Registry {
    /// The handle or name of the registry.
    #[serde(default)]
    pub handle: String,
    /// The URL of the registry.
    #[serde(default)]
    pub url: String,
    /// The human-readable display name of the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A short description of the registry's purpose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The prefix used for security advisories in this registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisory_prefix: Option<String>,
    /// The keys trusted for the whole registry: they must sign its Git
    /// commits (or snapshot) for `zoi sync` to accept it, and its archives.
    #[serde(default, skip_serializing_if = "skip_authorities")]
    pub authorities: Option<Vec<String>>,
    /// The keys that sign this registry's packages, by fingerprint: pinned
    /// from its `repo.yaml` the first time it is synced with keys. Archives
    /// from it must carry a signature by one of them (or by an authority).
    /// Unlike `authorities`, they say nothing about its commits.
    #[serde(default, skip_serializing_if = "skip_authorities")]
    pub signing_keys: Option<Vec<String>>
}

/// Returns the default registry specification version ("2").
fn default_registry_version() -> String {
    "2".to_string()
}

/// A pre-defined registry bundled with Zoi.
///
/// These are defined in `crates/core/src/builtin/registries/<handle>.yaml` and
/// are embedded into the binary at compile time. They describe registries that
/// Zoi recognizes out of the box for convenience and UX, but they are still
/// third-party registries. The only official registry for Zoi is the one marked
/// with `set: true` (Zoidberg), all the others should be treated with care.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BuiltinRegistry {
    /// The specification version of the registry definition.
    #[serde(default = "default_registry_version")]
    pub version: String,
    /// The unique handle/short identifier of the registry.
    pub handle: String,
    /// The human-readable display name of the registry.
    pub name: String,
    /// A short description of the registry's purpose.
    pub description: String,
    /// The Git URL of the registry repository.
    pub git: String,
    /// The default branch to fetch from the Git repository.
    pub branch: String,
    /// The type of the registry (e.g. "official" or "third-party"). Just like
    /// the `type` field of a repo in a registry's `repo.yaml`.
    #[serde(rename = "type")]
    pub registry_type: String,
    /// Whether this registry is the single `set` (default) registry for Zoi.
    #[serde(default)]
    pub set: bool
}

/// Configuration for remote policy enforcement.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct RemotePolicyConfig {
    /// The URL of the remote policy file.
    #[serde(default)]
    pub url: String,
    /// The URL of the signature for the remote policy file.
    #[serde(default)]
    pub signature_url: String,
    /// The list of trusted PGP keys for verifying the remote policy signature.
    #[serde(default)]
    pub trusted_keys: Vec<String>
}

/// The global Zoi configuration.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Config {
    /// The list of repository tiers enabled globally.
    #[serde(default)]
    pub repos: Vec<String>,
    /// The list of supported package managers.
    #[serde(default)]
    pub package_managers: Option<Vec<String>>,
    /// The primary native package manager for the system.
    #[serde(default)]
    pub native_package_manager: Option<String>,
    /// Whether telemetry collection is enabled.
    #[serde(default)]
    pub telemetry_enabled: bool,
    /// Whether audit logging is enabled.
    #[serde(default = "enabled")]
    pub audit_log_enabled: bool,
    /// The default registry configuration.
    #[serde(default)]
    pub default_registry: Option<Registry>,
    /// The list of additional registries.
    #[serde(default)]
    pub added_registries: Vec<Registry>,
    /// The list of third-party Git repositories to include in resolution.
    #[serde(default)]
    pub git_repos: Vec<String>,
    /// Whether rollback functionality is enabled.
    #[serde(default = "default_rollback_enabled")]
    pub rollback_enabled: bool,
    /// The local policy configuration.
    #[serde(default)]
    pub policy: Policy,
    /// The remote policy configuration.
    #[serde(default)]
    pub remote_policy: Option<RemotePolicyConfig>,
    /// The maximum number of concurrent jobs to use for builds and downloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<usize>,
    /// The maximum number of archives downloaded at once from one server,
    /// separate from `jobs` (6 when unset, one per CPU when 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_jobs: Option<usize>,
    /// Whether to protect the Zoi database from unauthorized modifications.
    #[serde(default)]
    pub protect_db: bool,
    /// The maximum depth for recursive dependency resolution.
    #[serde(default)]
    pub max_resolution_depth: Option<u8>,
    /// Whether Zoi should operate in offline mode.
    #[serde(default)]
    pub offline_mode: bool,
    /// Whether a detected (automatic) requirement that no known package
    /// provides fails the install instead of only warning (see
    /// `zoi_core::autodeps`). `ZOI_STRICT_AUTO_DEPS=1` turns it on too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strict_auto_deps: bool,
    /// Whether `zoi uninstall` and `zoi update` also remove the packages
    /// installed as dependencies that nothing installed needs any more (dnf's
    /// `clean_requirements_on_remove`). On by default; `--keep-deps` keeps
    /// them this time, and `zoi autoremove` removes them later.
    #[serde(default = "default_clean_requirements_on_remove")]
    pub clean_requirements_on_remove: bool,
    /// System packages that are only removed with `--remove-protected`,
    /// besides those that always are (see `zoi_uninstall::protected`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_packages: Vec<String>,
    /// Those that are not protected, although their recipe says so. Only the
    /// system's configuration has it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unprotected_packages: Vec<String>,
    /// The list of directories where packages are stored.
    #[serde(default)]
    pub pkg_dirs: Vec<String>,
    /// The list of mirror URLs for the package cache.
    #[serde(default)]
    pub cache_mirrors: Vec<String>,
    /// A map of package names to pinned versions.
    #[serde(default, serialize_with = "sorted")]
    pub versions: HashMap<String, String>,
    /// The maximum number of system generations to keep for rollbacks.
    #[serde(default = "default_system_generations_limit")]
    pub system_generations_limit: u32,
    /// The maximum number of deltas to apply one after the other when
    /// upgrading a package to a newer version.
    #[serde(default = "default_max_delta_steps")]
    pub max_delta_steps: u32,
    /// Whether the cached archives of earlier builds are deleted when a
    /// package was updated.
    #[serde(default = "default_clean_old_archives")]
    pub clean_old_archives: bool,
    /// The number of previously installed kernels to keep bootable.
    ///
    /// Zoi removes a package's old files when a package is upgraded, which for
    /// a kernel means the previous image and module tree disappear. Keeping a
    /// configurable number of them is what makes a bad kernel update
    /// recoverable: the boot menu still offers the kernel you were running on
    /// before. Set to `0` to keep only the installed kernel.
    #[serde(default = "default_kernel_retention")]
    pub kernel_retention: u32,
    /// When `ZoiOS` takes a btrfs snapshot of `/` before changing the
    /// system (see [`SnapshotPolicy`]). Snapshots are kept as long as
    /// generations are (`system_generations_limit`).
    #[serde(default)]
    pub snapshots: SnapshotPolicy,
    /// How many btrfs snapshots of `/` taken before a change of what the
    /// system starts with (a kernel, systemd, a bootloader) are kept,
    /// besides the others. `0` is no limit.
    #[serde(default = "default_snapshots_keep_important")]
    pub snapshots_keep_important: u32,
    /// The percentage of the filesystem to keep free: old btrfs snapshots
    /// of `/` are deleted for it, but not the last two. `0` turns it off.
    #[serde(default = "default_snapshots_min_free")]
    pub snapshots_min_free: u32
}

/// When `ZoiOS` snapshots its root subvolume before a change, on a btrfs
/// root with a `/.snapshots` subvolume (as Parlex installs have). Nothing
/// is snapshotted on other filesystems.
#[derive(
    Debug, Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq,
)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotPolicy {
    /// Before `zoi system apply` and rollbacks, and before every
    /// system-scope install, update and uninstall.
    Auto,
    /// Before `zoi system apply` and rollbacks, and before system-scope
    /// updates (the default).
    #[default]
    Upgrades,
    /// Only before `zoi system apply` and rollbacks.
    ApplyOnly,
    /// Never automatically (`zoi system snapshot create` still works).
    #[serde(alias = "none", alias = "false")]
    Off
}

/// Default system generations limit.
fn default_system_generations_limit() -> u32 {
    4
}

/// Old archives are deleted by default.
fn default_clean_old_archives() -> bool {
    true
}

/// Default maximum delta steps.
fn default_max_delta_steps() -> u32 {
    3
}

/// Default number of retained kernels.
///
/// Three matches what Fedora ships, and is the smallest number that still
/// leaves a working fallback after two consecutive bad updates.
fn default_kernel_retention() -> u32 {
    3
}

/// Default number of snapshots kept from before important changes.
fn default_snapshots_keep_important() -> u32 {
    4
}

/// Default percentage of the filesystem snapshots leave free.
fn default_snapshots_min_free() -> u32 {
    10
}

/// Default for removing unneeded dependencies on uninstall.
fn default_clean_requirements_on_remove() -> bool {
    true
}

/// Default rollback enabled status.
fn default_rollback_enabled() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            repos: Vec::new(),
            package_managers: None,
            native_package_manager: None,
            telemetry_enabled: false,
            audit_log_enabled: true,
            default_registry: None,
            added_registries: Vec::new(),
            git_repos: Vec::new(),
            rollback_enabled: true,
            policy: Policy::default(),
            remote_policy: None,
            jobs: None,
            download_jobs: None,
            protect_db: false,
            max_resolution_depth: None,
            offline_mode: false,
            strict_auto_deps: false,
            clean_requirements_on_remove: true,
            protected_packages: Vec::new(),
            unprotected_packages: Vec::new(),
            pkg_dirs: Vec::new(),
            cache_mirrors: Vec::new(),
            versions: HashMap::new(),
            system_generations_limit: 4,
            max_delta_steps: default_max_delta_steps(),
            clean_old_archives: default_clean_old_archives(),
            kernel_retention: default_kernel_retention(),
            snapshots: SnapshotPolicy::default(),
            snapshots_keep_important: default_snapshots_keep_important(),
            snapshots_min_free: default_snapshots_min_free()
        }
    }
}

/// Policy settings for enforcing constraints on Zoi's operation.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct Policy {
    /// Whether repository settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub repos_unoverridable: bool,
    /// Whether telemetry settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub telemetry_enabled_unoverridable: bool,
    /// Whether audit logging settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub audit_log_enabled_unoverridable: bool,
    /// Whether rollback settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub rollback_enabled_unoverridable: bool,
    /// Whether default registry settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub default_registry_unoverridable: bool,
    /// Whether added registries settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub added_registries_unoverridable: bool,
    /// Whether Git repository settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub git_repos_unoverridable: bool,
    /// Whether allow/deny lists are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_deny_lists_unoverridable: bool,
    /// Whether signature enforcement settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub signature_enforcement_unoverridable: bool,
    /// Whether database protection settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub protect_db_unoverridable: bool,
    /// Whether maximum resolution depth settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub max_resolution_depth_unoverridable: bool,
    /// Whether maximum delta steps settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub max_delta_steps_unoverridable: bool,
    /// Whether the setting to delete old archives is unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub clean_old_archives_unoverridable: bool,
    /// Whether protected packages stay, even with `--remove-protected` or
    /// when `unprotected_packages` has them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub protected_packages_unoverridable: bool,
    /// Whether kernel retention settings can be overridden.
    #[serde(default, skip_serializing_if = "is_false")]
    pub kernel_retention_unoverridable: bool,
    /// Whether offline mode settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub offline_mode_unoverridable: bool,
    /// Whether package directory settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pkg_dirs_unoverridable: bool,
    /// Whether cache mirror settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cache_mirrors_unoverridable: bool,
    /// Whether concurrent job settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub jobs_unoverridable: bool,
    /// Whether security advisory enforcement settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub advisory_enforcement_unoverridable: bool,
    /// Whether system generations limit settings are unoverridable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub system_generations_limit_unoverridable: bool,

    /// List of allowed package licenses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_licenses: Option<Vec<String>>,
    /// List of denied package licenses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_licenses: Option<Vec<String>>,

    /// List of explicitly allowed packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_packages: Option<Vec<String>>,
    /// List of explicitly denied packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_packages: Option<Vec<String>>,

    /// List of allowed repository URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_repos: Option<Vec<String>>,
    /// List of denied repository URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_repos: Option<Vec<String>>,

    /// Policy for enforcing cryptographic signatures on packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_enforcement: Option<SignatureEnforcementPolicy>
}

/// Policy for enforcing cryptographic signatures on packages.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct SignatureEnforcementPolicy {
    /// Whether signature enforcement is enabled.
    #[serde(default)]
    pub enable: bool,
    /// List of trusted PGP keys.
    #[serde(default)]
    pub trusted_keys: Vec<String>,
    /// Whether a package, registry snapshot or registry commit must carry a
    /// valid post-quantum signature (ML-DSA or SLH-DSA, RFC 9980) from a
    /// trusted key. A file that is only signed with classical keys is then
    /// rejected, even if those signatures are valid, so an attacker who can
    /// forge classical signatures cannot downgrade the check. This applies
    /// whenever such a signature is checked, whether or not `enable` is set.
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_post_quantum: bool
}

/// Helper function for serde to skip serializing false booleans.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

/// A simplified version of an install manifest that can be easily shared or
/// compared.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SharableInstallManifest {
    /// Name of the package.
    pub name: String,
    /// Version of the package.
    pub version: String,
    /// Repository tier.
    pub repo: String,
    /// Registry handle.
    pub registry_handle: String,
    /// Installation scope.
    pub scope: Scope,
    /// Sub-package name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_package: Option<String>,
    /// Chosen dependency options.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chosen_options: Vec<String>,
    /// Chosen optional dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chosen_optionals: Vec<String>
}

/// The root structure of a `packages.json` registry index file (Specification
/// v2).
///
/// This file is generated by `zoi registry generate-metadata` and acts as a
/// highly optimized, centralized index of every `.pkg.lua` file in a registry.
/// It allows Zoi clients to perform SAT resolution without downloading or
/// evaluating thousands of Lua scripts locally.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RegistryIndexV2 {
    /// The registry index specification version (always "2").
    pub version: String,
    /// A map of package identifiers (`@repo/name`) to their pre-computed
    /// metadata.
    pub packages: BTreeMap<String, PurlPackageIndexV2>
}

/// Pre-computed metadata for a package in the registry index.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PurlPackageIndexV2 {
    /// Repository tier.
    pub repo: String,
    /// Repository trust type.
    pub repo_type: String,
    /// Version string.
    pub version: String,
    /// Version precedence epoch.
    #[serde(default)]
    pub epoch: u32,
    /// Revision string.
    pub revision: String,
    /// Short description.
    pub description: String,
    /// Default scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    /// Allowed scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<Scope>>,
    /// Allowed scopes of individual sub-packages, where they differ.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sub_scopes: BTreeMap<String, Vec<Scope>>,
    /// Available sub-packages.
    pub sub_packages: Vec<String>,
    /// Main sub-packages.
    pub main_sub_packages: Vec<String>,
    /// Known vulnerabilities.
    pub vuln: Vec<MiniVulnerability>,
    /// Resolved dependencies.
    pub dependencies: Option<DependenciesV2>,
    /// SPDX license expression. This and the fields below are for
    /// displaying and searching packages (such as on a website); resolution
    /// does not use them, and indexes without them stay valid.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub license: String,
    /// Upstream homepage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    /// Upstream source repository.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub git: String,
    /// Name to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Full description, as Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_description: Option<String>,
    /// URL of the icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Pictures of the software.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<PackageScreenshot>,
    /// What the software is for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Search tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Commands the package installs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<String>,
    /// Commands each sub-package installs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sub_bins: BTreeMap<String, Vec<String>>,
    /// Supported platforms (e.g. `linux-amd64`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    /// Build types (e.g. `source`, `pre-compiled`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Maintainer's name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub maintainer: String,
    /// Upstream author's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// How a system other than `ZoiOS` can provide the package itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<Compat>,
    /// `compat` for individual sub-packages.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sub_compat: BTreeMap<String, Compat>,
    /// Whether a system cannot do without it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    /// `protected` for individual sub-packages.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sub_protected: BTreeMap<String, bool>
}

/// Resolved dependencies in a simplified format (V2).
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct DependenciesV2 {
    /// Runtime dependencies.
    #[serde(default)]
    pub runtime: Vec<String>,
    /// Build-time dependencies.
    #[serde(default)]
    pub build: Vec<BuildDependencyV2>,
    /// Test-time dependencies.
    #[serde(default)]
    pub test: Vec<String>
}

/// A build dependency with its associated build type.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct BuildDependencyV2 {
    /// The build type (e.g. "source", "prebuilt").
    #[serde(rename = "type")]
    pub build_type: String,
    /// The list of required packages for this build type.
    pub packages: Vec<String>
}

/// The root structure of a `zoi.lock` file (Specification v2).
///
/// This lockfile guarantees absolute reproducibility for project environments.
/// Instead of just pinning versions, it pins:
/// - Registry Revisions: The exact Git commit SHAs of the registries used to
///   resolve packages.
/// - Package Hashes: Expected checksums for every installed package directory.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ZoiLockV2 {
    /// The lockfile specification version (always "2").
    pub version: String,
    /// A map of registry handles to their pinned Git URLs and commit
    /// revisions.
    #[serde(default)]
    pub registries: BTreeMap<String, LockRegistryV2>,
    /// A map of package identifiers to their fully resolved installation
    /// state.
    #[serde(default)]
    pub installed_packages: BTreeMap<String, LockPackageDetailV2>,
    /// The target platform this lockfile was generated for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The project manifest captured by this lockfile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<LockManifestV2>,
    /// The project configuration captured by this lockfile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<LockProjectV2>,
    /// Imported projects keyed by repository URL.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub imports: BTreeMap<String, LockImportV2>,
    /// The package requirements declared at the project root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub root_requirements: Vec<LockRequirementV2>
}

/// Detailed lock information for a project manifest.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct LockManifestV2 {
    /// The path of the project manifest.
    #[serde(default)]
    pub path: String,
    /// The hash of the project manifest.
    #[serde(default)]
    pub hash: String
}

/// Detailed lock information for a project configuration.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct LockProjectV2 {
    /// The hash of the project manifest.
    #[serde(default)]
    pub manifest_hash: String,
    /// The hash of the task configuration.
    #[serde(default)]
    pub tasks_hash: String,
    /// The hash of the environment configuration.
    #[serde(default)]
    pub environments_hash: String,
    /// The hash of the shell configuration.
    #[serde(default)]
    pub shell_hash: String,
    /// The hash of the check configuration.
    #[serde(default)]
    pub checks_hash: String,
    /// Whether the project is local to the lockfile.
    #[serde(default)]
    pub local: bool
}

/// A package requirement captured in the lockfile.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct LockRequirementV2 {
    /// The source from which the requirement was declared.
    #[serde(default)]
    pub source: String,
    /// The identifier of the requirement's declarer.
    #[serde(default)]
    pub declared_by: String,
    /// The normalized requirement specification.
    #[serde(default)]
    pub spec: serde_json::Value
}

/// Detailed lock information for an imported project.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct LockImportV2 {
    /// The URL of the imported repository.
    #[serde(default)]
    pub repo: String,
    /// The revision requested from the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_revision: Option<String>,
    /// The exact revision resolved from the repository.
    #[serde(default)]
    pub resolved_revision: String,
    /// The hash of the imported project manifest.
    #[serde(default)]
    pub manifest_hash: String,
    /// The path of the imported project within the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Exports made available by the imported project, keyed by export name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exports: BTreeMap<String, String>
}

/// The resolved source of an installed package.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct LockPackageSourceV2 {
    /// The source kind used to resolve the package.
    #[serde(default)]
    pub kind: String,
    /// The original source request.
    #[serde(default)]
    pub request: String,
    /// The resolved source URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The resolved source revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The source path within the resolved source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The hash of the package definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_hash: Option<String>
}

/// Detailed lock information for a registry.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct LockRegistryV2 {
    /// The exact Git revision of the registry.
    pub revision: String,
    /// The URL of the registry.
    pub url: String
}

/// Detailed lock information for an installed package.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct LockPackageDetailV2 {
    /// The name of the package.
    pub name: String,
    /// The sub-package name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_package: Option<String>,
    /// The repository tier the package came from.
    pub repo: String,
    /// The trust level of the repository.
    pub repo_type: String,
    /// The version of the package.
    pub version: String,
    /// The version precedence epoch.
    #[serde(default)]
    pub epoch: u32,
    /// The revision of the package definition.
    pub revision: String,
    /// The handle of the registry the package was resolved from.
    pub registry: String,
    /// The reason why this package was installed.
    pub why: String,
    /// A short description of the package.
    pub description: String,
    /// The category of the installed package.
    #[serde(rename = "type")]
    pub package_type_install: String,
    /// The method used to install the package.
    pub install_method: String,
    /// The list of installed sub-packages.
    pub installed_sub_packages: Vec<String>,
    /// The platform for which the package was installed.
    pub platform: String,
    /// The SHA-512 hash of the installed package content.
    pub hash: String,
    /// The resolved dependencies of the package.
    pub dependencies: Option<DependenciesV2>,
    /// The resolved source of the package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<LockPackageSourceV2>,
    /// The hash of the package definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_hash: Option<String>,
    /// The package identifiers resolved as dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_dependencies: Vec<String>,
    /// The selected dependency options.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chosen_options: Vec<String>,
    /// The selected optional dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chosen_optionals: Vec<String>,
    /// The exact Git commit used as the package source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    /// The package identifiers that require this package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_by: Vec<String>,
    /// Dependencies the host system provided when this package was
    /// installed (their `compat` tables were satisfied), so Zoi installed
    /// none of them. `zoi doctor` checks the host still has them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_provided: Vec<HostProvidedDep>
}

/// A link to a Git repository in a repository configuration.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitLink {
    /// The type of link (e.g. "official").
    #[serde(rename = "type")]
    pub link_type: String,
    /// The URL of the Git repository.
    pub url: String
}

/// A link to a package index or archive in a repository configuration.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PkgLink {
    /// The type of link (e.g. "official").
    #[serde(rename = "type")]
    pub link_type: String,
    /// The URL of the package index or archive.
    pub url: String,
    /// Optional URL for PGP signature.
    pub pgp: Option<String>,
    /// Optional URL for checksum.
    pub hash: Option<String>,
    /// Optional URL for size information.
    pub size: Option<String>,
    /// Optional URL for file list.
    pub files: Option<String>,
    /// Optional URL for the dependencies the build detected (`.deps`).
    /// When absent, the `files` URL with `.files` replaced by `.deps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<String>
}

/// A link to a zstd-compressed registry database (`.zrepo`) in a repository
/// configuration.
///
/// A `.zrepo` is a zstd-compressed tar of the whole registry tree (`repo.yaml`,
/// `packages.json`, every `.pkg.lua` and `.sec.yaml`). It replaces a Git clone
/// as the way a client obtains registry content, which is much cheaper to
/// download for a fully materialized snapshot.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ZrepoLink {
    /// The type of link (e.g. "main").
    #[serde(rename = "type")]
    pub link_type: String,
    /// The URL of the `.zrepo` archive.
    pub url: String,
    /// Optional URL of the zsync control file describing the snapshot. When
    /// omitted, the control file is assumed to live at `<url>.zsync`.
    ///
    /// A snapshot is transferred as a sequence of independently compressed
    /// frames, one per registry file, so that a client holding an older
    /// snapshot can recover the entries it already has and fetch only the
    /// rest. A registry that publishes no control file is still usable; the
    /// snapshot is simply downloaded whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    /// Optional URL for PGP signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgp: Option<String>,
    /// Optional URL for checksum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Optional URL for size information.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>
}

/// A PGP public key in a repository configuration.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PgpKey {
    /// The name or identifier of the key.
    pub name: String,
    /// The PGP public key content.
    pub key: String
}

/// An entry for a sub-repository in a repository configuration.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RepoEntry {
    /// The name of the sub-repository.
    pub name: String,
    /// The type of the sub-repository.
    #[serde(rename = "type")]
    pub repo_type: String,
    /// Whether this sub-repository is active by default.
    pub active: bool
}

/// The structure of a `repo.yaml` repository configuration file.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RepoConfig {
    /// The version of the repository configuration format.
    #[serde(default = "default_version")]
    pub version: String,
    /// The name of the repository, as people read it. Its handle too, when
    /// `handle` is not set.
    pub name: String,
    /// What the registry is called in `#handle@repo/package`, and what its
    /// packages' IDs are made from. Read through [`RepoConfig::handle`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// A short description of the repository.
    pub description: String,
    /// The prefix used for security advisories in this repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisory_prefix: Option<String>,
    /// The list of Git repositories associated with this repository.
    ///
    /// Optional, because a registry may be published as a `zrepo` snapshot
    /// with no Git repository at all.
    #[serde(default)]
    pub git: Vec<GitLink>,
    /// The list of package indices or archives.
    #[serde(default)]
    pub pkg: Vec<PkgLink>,
    /// The list of zstd-compressed registry database archives.
    ///
    /// When present, clients fetch the registry content from a `.zrepo`
    /// snapshot instead of cloning the Git repository named in `git`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zrepo: Vec<ZrepoLink>,
    /// Optional URL to a pre-compiled database.
    #[serde(default)]
    pub db: Option<String>,
    /// Digest of the pre-compiled database at `db`, as `sha512-<hex>`,
    /// `sha256-<hex>`, or bare SHA-512 hex.
    ///
    /// A downloaded database is only used when it matches. Registries with
    /// signing authorities only use a pre-compiled database when this is set,
    /// because the signature covers `repo.yaml` (and so this digest) but not
    /// the database itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_hash: Option<String>,
    /// The registry makes a new signed state at least every this many days.
    /// A sync warns when the newest it gets is older.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<u32>,
    /// Every package archive of the registry names the package and build it
    /// is in its manifest: one that does not is refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_package_identity: bool,
    /// The list of PGP keys for verification.
    #[serde(default)]
    pub pgp: Vec<PgpKey>,
    /// The list of sub-repositories.
    #[serde(default)]
    pub repos: Vec<RepoEntry>
}

impl RepoConfig {
    /// The registry's handle: the `handle` field, else its name. It comes
    /// from the registry, so it must be validated before it is used in a
    /// path.
    #[must_use]
    pub fn handle(&self) -> &str {
        self.handle
            .as_deref()
            .filter(|handle| !handle.is_empty())
            .unwrap_or(&self.name)
    }
}

/// Information about a pre-built package.
#[derive(Debug, Clone)]
pub struct PrebuiltInfo {
    /// The folder of its repository, in the archive cache and in folders of
    /// archives ([`crate::cache::archive_folder`]).
    pub folder: PathBuf,
    /// The final download URL for the package archive.
    pub final_url: String,
    /// Optional URL for the PGP signature.
    pub pgp_url: Option<String>,
    /// Optional URL for the checksum.
    pub hash_url: Option<String>,
    /// Optional URL for the size information.
    pub size_url: Option<String>,
    /// Optional URL for the file list.
    pub files_url: Option<String>,
    /// The archive at the registry's `mirror` links, tried in order when
    /// `final_url` fails or stalls. The archive's hash and signature are
    /// checked the same whichever one it came from.
    pub mirror_urls: Vec<String>
}

/// The type of source from which a package is installed.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum SourceType {
    /// An official repository tier.
    OfficialRepo,
    /// A third-party repository URL.
    UntrustedRepo(String),
    /// A Git repository URL.
    GitRepo(String),
    /// A local `.pkg.lua` or `.zpa` file.
    LocalFile,
    /// A direct URL to a package definition or archive.
    Url
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names `a` to `p`, in the order of the alphabet.
    fn names() -> Vec<String> {
        ('a'..='p').map(String::from).collect()
    }

    /// Whether `json` has the names in that order after `field`.
    fn in_order(json: &str, field: &str) -> bool {
        let after = json
            .split_once(&format!("\"{field}\":{{"))
            .map(|(_, rest)| rest)
            .expect(field);
        let at: Vec<usize> = names()
            .iter()
            .map(|n| after.find(&format!("\"{n}\":")).expect("name"))
            .collect();
        at.is_sorted()
    }

    #[test]
    fn maps_are_written_in_the_order_of_their_keys() {
        let lists = || {
            Some(
                names()
                    .into_iter()
                    .rev()
                    .map(|n| (n.clone(), vec![n]))
                    .collect::<HashMap<_, _>>()
            )
        };
        let package = Package {
            sub_bins: lists(),
            sub_provides: lists(),
            sub_conflicts: lists(),
            sub_backup: lists(),
            sub_replaces: lists(),
            versions: Some(
                names().into_iter().map(|n| (n.clone(), n)).collect()
            ),
            ..Default::default()
        };
        let json = serde_json::to_string(&package).expect("json");
        for field in [
            "sub_bins",
            "sub_provides",
            "sub_conflicts",
            "sub_backup",
            "sub_replaces",
            "versions"
        ] {
            assert!(in_order(&json, field), "{field}: {json}");
        }

        let group = ComplexDependencyGroup {
            sub_packages: Some(
                names()
                    .into_iter()
                    .map(|n| (n.clone(), DependencyGroup::Simple(vec![n])))
                    .collect()
            ),
            ..Default::default()
        };
        let json = serde_json::to_string(&group).expect("json");
        assert!(in_order(&json, "sub_packages"), "{json}");
    }

    #[test]
    fn a_missing_map_is_still_read_and_written() {
        let json = serde_json::to_string(&Package::default()).expect("json");
        assert!(json.contains("\"versions\":null"), "{json}");
        assert!(!json.contains("sub_bins"), "{json}");
        let service: CiConfig = serde_json::from_str("{}").expect("empty");
        assert!(service.tags.is_none());
    }
}
