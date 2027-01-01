use std::collections::HashMap;
use std::fs;
use std::io::{Write, stdin, stdout};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Result, anyhow};
use clap_complete::Shell;
use colored::Colorize;
use crossterm::tty::IsTty;
#[cfg(unix)]
use nix;
use sha2::{Digest, Sha512};

use crate::progress::Code;

/// How long connecting to a server (DNS, TCP and TLS) may take. A dead host or
/// mirror fails this fast instead of holding a download slot for a whole
/// stall timeout.
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How long one step of a metadata request may take: waiting for the
/// response headers, and reading the whole body with `text()`, `bytes()` or
/// `json()`. Those bodies are small (hashes, sizes, file lists, repo.yaml),
/// so this bounds the request as a whole.
pub const HTTP_METADATA_TIMEOUT: Duration = Duration::from_mins(1);

/// How long a streamed download may go without receiving a single byte
/// before it is given up as stalled. A download that is slow but still
/// progressing is never cut off, however long it takes.
pub const HTTP_STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The builder both of Zoi's HTTP clients start from: rustls, HTTP/2 when
/// the server offers it over ALPN (HTTP/1.1 otherwise), and a connect
/// timeout.
///
/// The blocking client applies `timeout` per operation, not to the request
/// as a whole: sending waits that long for the response headers, every
/// `Read::read` on the response that long for its next bytes, and `text()`
/// and friends that long for the whole body.
fn http_client_builder(timeout: Duration) -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder()
        .user_agent("zoi")
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(timeout)
        .tls_backend_rustls()
}

/// Returns the shared client stored in `cell`, building it with `build` on
/// first use. Fails in offline mode.
fn shared_http_client(
    cell: &'static OnceLock<reqwest::blocking::Client>,
    build: fn() -> reqwest::blocking::ClientBuilder
) -> Result<&'static reqwest::blocking::Client> {
    if crate::offline::is_offline() {
        return Err(Code::Offline.mark(anyhow!(
            "Cannot create HTTP client: Zoi is in offline mode."
        )));
    }
    if let Some(client) = cell.get() {
        return Ok(client);
    }
    let client = build()
        .build()
        .map_err(|e| anyhow!("Failed to build HTTP client: {e}"))?;
    let _ = cell.set(client);
    cell.get()
        .ok_or_else(|| anyhow!("HTTP client should be set but was missing"))
}

/// Creates an HTTP client with Zoi's default configuration, for metadata
/// and other small requests: each step is bounded by
/// [`HTTP_METADATA_TIMEOUT`], so reading a whole response with `text()` or
/// `bytes()` cannot hang.
///
/// Archives and other large files are streamed with
/// [`get_download_client`] instead.
///
/// # Errors
///
/// Returns an error if Zoi is in offline mode or if the HTTP client cannot be
/// built.
pub fn get_http_client() -> Result<&'static reqwest::blocking::Client> {
    /// The client, built on first use.
    static HTTP_CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    shared_http_client(&HTTP_CLIENT, || {
        http_client_builder(HTTP_METADATA_TIMEOUT)
    })
}

/// Creates the HTTP client for streaming downloads (archives, signatures,
/// deltas). It has no limit on a download's total time: only a stall, no
/// byte arriving for [`HTTP_STALL_TIMEOUT`], fails one. Shared by every
/// download in the process, so over HTTP/2 the archives from one host share
/// a single connection; its flow-control window adapts to the link, so one
/// large archive is not held back by HTTP/2's small default window.
///
/// Read the response with `Read` (or `copy_to`) in chunks: reading it whole
/// with `bytes()` is bounded by the stall timeout as a whole.
///
/// # Errors
///
/// Returns an error if Zoi is in offline mode or if the HTTP client cannot be
/// built.
pub fn get_download_client() -> Result<&'static reqwest::blocking::Client> {
    /// The client, built on first use.
    static DOWNLOAD_CLIENT: OnceLock<reqwest::blocking::Client> =
        OnceLock::new();
    shared_http_client(&DOWNLOAD_CLIENT, || {
        http_client_builder(HTTP_STALL_TIMEOUT).http2_adaptive_window(true)
    })
}

/// Builds a client like [`get_download_client`]'s that names itself
/// `user_agent`, for a server that serves only programs it knows.
///
/// # Errors
///
/// Returns an error if Zoi is in offline mode or if the HTTP client cannot be
/// built.
pub fn build_download_client(
    user_agent: &str
) -> Result<reqwest::blocking::Client> {
    if crate::offline::is_offline() {
        return Err(Code::Offline.mark(anyhow!(
            "Cannot create HTTP client: Zoi is in offline mode."
        )));
    }
    http_client_builder(HTTP_STALL_TIMEOUT)
        .http2_adaptive_window(true)
        .user_agent(user_agent)
        .build()
        .map_err(|e| anyhow!("Failed to build HTTP client: {e}"))
}

/// Builds a blocking HTTP client with a custom timeout.
///
/// # Errors
///
/// Returns an error if Zoi is in offline mode or if the HTTP client cannot be
/// built.
pub fn build_blocking_http_client(
    timeout_secs: u64
) -> Result<reqwest::blocking::Client> {
    if crate::offline::is_offline() {
        return Err(Code::Offline.mark(anyhow!(
            "Cannot create HTTP client: Zoi is in offline mode."
        )));
    }
    let client = reqwest::blocking::Client::builder()
        .user_agent("zoi")
        .timeout(Duration::from_secs(timeout_secs))
        .use_rustls_tls()
        .build()?;
    Ok(client)
}

/// Points a package's `latest` link at its `version` directory.
///
/// The link holds just the version name, relative to the package directory.
/// An absolute target would embed wherever the store happened to be when it
/// was written: building into a sysroot (`--root`, `zoi system distro
/// build`) it named the host path of the target, which no longer exists
/// once that system boots, and a relative `--root` made every link dangle
/// immediately.
///
/// On Unix the old link is replaced in one step: packages are installed in
/// parallel, and to another one that looks at this one in between it would not
/// be installed. A kill can leave the new link behind as `.latest-*`: names
/// that start with a dot are no versions.
///
/// # Errors
///
/// Returns an error if the link cannot be replaced.
pub fn link_latest(package_dir: &Path, version: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let link = package_dir.join("latest");
        if link.is_dir() && !link.is_symlink() {
            fs::remove_dir_all(&link)?;
        }
        tempfile::Builder::new()
            .prefix(".latest-")
            .make_in(package_dir, |path| {
                std::os::unix::fs::symlink(version, path)
            })?
            .into_temp_path()
            .persist(&link)
            .map_err(|e| e.error)
    }
    #[cfg(not(unix))]
    {
        // Junctions need an absolute target.
        symlink_dir(&package_dir.join(version), &package_dir.join("latest"))
    }
}

/// Removes the symbolic link (or junction) `link`, never what it points to.
///
/// # Errors
///
/// Returns an error if the link cannot be removed.
pub fn remove_link(link: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt as _;
        // Windows removes a link to a directory as a directory.
        if fs::symlink_metadata(link)?.file_type().is_symlink_dir() {
            return fs::remove_dir(link);
        }
        // Where links are not allowed, a shim can be the running Zoi under
        // another name, which can be moved but not removed.
        if is_zoi_shim(link) {
            return fs::remove_file(link).or_else(|error| {
                let aside = tempfile::Builder::new()
                    .prefix("zoi-removed-")
                    .tempdir()?
                    .keep()
                    .join("shim");
                fs::rename(link, aside).map_err(|_| error)
            });
        }
    }
    fs::remove_file(link)
}

/// Sets the modification time of the file at `path`.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or its time not be set.
pub fn set_modified(
    path: &Path,
    time: std::time::SystemTime
) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    // Its owner may set the time of a file they may not write to.
    #[cfg(not(windows))]
    options.read(true);
    #[cfg(windows)]
    {
        /// The right to change times (`FILE_WRITE_ATTRIBUTES`), which a
        /// file opened for reading lacks and a read-only file still gives.
        const WRITE_ATTRIBUTES: u32 = 0x100;
        std::os::windows::fs::OpenOptionsExt::access_mode(
            &mut options,
            WRITE_ATTRIBUTES
        );
    }
    options
        .open(path)?
        .set_times(fs::FileTimes::new().set_modified(time))
}

/// Creates a symbolic link for a directory, handling platform-specific
/// requirements.
///
/// # Errors
///
/// Returns an error if the symlink or directory operations fail.
pub fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    if link.exists() || link.is_symlink() {
        if link.is_dir() && !link.is_symlink() {
            fs::remove_dir_all(link)?;
        } else {
            remove_link(link)?;
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_err()
            && junction::create(target, link).is_err()
        {
            copy_dir_all(target, link)?;
        }
    }
    Ok(())
}

/// Checks if a command exists in the system's PATH.
///
/// A name with a `/` names a file directly. Otherwise every `PATH` entry is
/// searched for an executable file of that name (an empty entry is the
/// current directory), as `command -v` does, without starting a shell.
pub fn command_exists(command: &str) -> bool {
    if cfg!(target_os = "windows") {
        return Command::new("where")
            .arg(command)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
    }
    if command.is_empty() {
        return false;
    }
    if command.contains('/') {
        return is_executable_file(Path::new(command));
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let dir = if dir.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            dir
        };
        is_executable_file(&dir.join(command))
    })
}

/// How long before a cached read a file must have last changed for the
/// cache to trust its timestamp. File systems store modification times with
/// the kernel's tick (at most 10 ms), so a file written twice within one tick
/// keeps its timestamp; a value read from a file that changed this recently
/// is not reused.
const STAMP_SETTLE: Duration = Duration::from_millis(100);

/// [`STAMP_SETTLE`] of a filesystem that stores whole seconds (or two of them,
/// as FAT does).
const COARSE_STAMP_SETTLE: Duration = Duration::from_secs(2);

/// What a file looked like when a value was derived from it: its identity,
/// size and modification time. A [`FileCache`] reuses the value only while
/// the stamp is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileStamp {
    /// Size in bytes.
    len: u64,
    /// Modification time, in nanoseconds since the Unix epoch.
    modified_ns: i128,
    /// Device number (0 where the platform has none).
    dev: u64,
    /// Inode number (0 where the platform has none).
    ino: u64
}

impl FileStamp {
    /// The stamp of the file at `path` (links followed), or `None` when there
    /// is no such file.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        let modified_ns = metadata.modified().ok().map_or(0, |time| match time
            .duration_since(std::time::UNIX_EPOCH)
        {
            Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
            Err(e) => i128::try_from(e.duration().as_nanos())
                .map_or(i128::MIN, |n| -n)
        });
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let (dev, ino) = (0, 0);
        Some(Self {
            len: metadata.len(),
            modified_ns,
            dev,
            ino
        })
    }

    /// Whether the file last changed long enough before `read_at` that any
    /// later write is bound to change the stamp (see [`STAMP_SETTLE`]).
    #[must_use]
    pub fn settled_before(&self, read_at: std::time::SystemTime) -> bool {
        let Ok(read_ns) = read_at.duration_since(std::time::UNIX_EPOCH) else {
            return false;
        };
        let read_ns = i128::try_from(read_ns.as_nanos()).unwrap_or(i128::MAX);
        let settle = if self.modified_ns % 1_000_000_000 == 0 {
            COARSE_STAMP_SETTLE
        } else {
            STAMP_SETTLE
        };
        let settle = i128::try_from(settle.as_nanos()).unwrap_or(0);
        self.modified_ns.saturating_add(settle) <= read_ns
    }
}

/// Generation of the run-scoped caches; see [`invalidate_run_caches`].
static RUN_CACHE_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// The current generation of the run-scoped caches. A cached value recorded
/// under an older generation is not reused.
#[must_use]
pub fn run_cache_generation() -> u64 {
    RUN_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Drops every run-scoped cache ([`FileCache`]s, the merged configuration,
/// resolved sources and evaluated recipes). Code that rewrites what those
/// caches derive from (a sync, a configuration write) calls this, so a
/// lookup later in the same run sees the change.
pub fn invalidate_run_caches() {
    RUN_CACHE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// One value a [`FileCache`] holds.
struct FileCacheEntry<V> {
    /// The file's stamp when the value was derived (`None`: no file).
    stamp: Option<FileStamp>,
    /// When the value was derived.
    loaded_at: std::time::SystemTime,
    /// [`run_cache_generation`] when the value was derived.
    generation: u64,
    /// The value.
    value: V
}

/// A run-scoped cache of values derived from single files (a parsed
/// configuration or `repo.yaml`), keyed by path.
///
/// A value is reused only while the file's [`FileStamp`] is unchanged, the
/// file had settled before the value was read (a file written moments ago is
/// read again every time) and no [`invalidate_run_caches`] happened since.
/// Checking costs one `stat`.
pub struct FileCache<V> {
    /// The cached values, by path.
    entries: std::sync::Mutex<Option<HashMap<PathBuf, FileCacheEntry<V>>>>
}

impl<V: Clone> Default for FileCache<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Clone> FileCache<V> {
    /// An empty cache.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: std::sync::Mutex::new(None)
        }
    }

    /// The value derived from the file at `path`: the cached one while it is
    /// current, else `load()`'s (cached when the file did not change while
    /// it ran). Errors are not cached.
    ///
    /// # Errors
    ///
    /// Returns `load`'s error.
    pub fn get_or_load<E>(
        &self,
        path: &Path,
        load: impl FnOnce() -> std::result::Result<V, E>
    ) -> std::result::Result<V, E> {
        let stamp = FileStamp::of(path);
        let generation = run_cache_generation();
        {
            let guard = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.as_ref().and_then(|map| map.get(path))
                && entry.generation == generation
                && entry.stamp == stamp
                && stamp.is_none_or(|s| s.settled_before(entry.loaded_at))
            {
                return Ok(entry.value.clone());
            }
        }
        let loaded_at = std::time::SystemTime::now();
        let value = load()?;
        if FileStamp::of(path) == stamp {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get_or_insert_with(HashMap::new).insert(
                path.to_path_buf(),
                FileCacheEntry {
                    stamp,
                    loaded_at,
                    generation,
                    value: value.clone()
                }
            );
        }
        Ok(value)
    }
}

/// Returns a standard Zoi platform identifier (e.g. "linux-amd64",
/// "windows-arm64").
///
/// This string is used extensively in registries and package definitions to
/// handle platform-specific dependencies and build artifacts.
///
/// # Errors
///
/// Returns an error if the current operating system or architecture is
/// unsupported.
pub fn get_platform() -> Result<String> {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" | "darwin" => "macos",
        "windows" => "windows",
        unsupported_os => {
            return Err(anyhow!(
                "Unsupported operating system: {unsupported_os}"
            ));
        }
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        "x86" | "i386" | "i686" => "386",
        unsupported_arch => {
            return Err(anyhow!(
                "Unsupported architecture: {unsupported_arch}"
            ));
        }
    };
    Ok(format!("{os}-{arch}"))
}

/// Returns the home directory of the current user, or the original user if run
/// via sudo or doas.
pub fn get_user_home() -> Option<PathBuf> {
    if let Ok(user_var) =
        std::env::var("SUDO_USER").or_else(|_| std::env::var("DOAS_USER"))
    {
        #[cfg(unix)]
        {
            use nix::unistd::User;
            if let Ok(Some(user)) = User::from_name(&user_var) {
                return Some(user.dir);
            }
        }
        #[cfg(not(unix))]
        let _ = user_var;
    }
    home::home_dir()
}

/// Returns Zoi's user configuration directory according to the XDG Base
/// Directory specification.
///
/// # Errors
///
/// Returns an error if no suitable user configuration directory can be found.
pub fn get_user_config_dir() -> Result<PathBuf> {
    Ok(crate::sysroot::apply_sysroot(get_host_user_config_dir()?))
}

/// The user's configuration directory on the host, ignoring any sysroot:
/// for the settings about the machine that builds a target root.
///
/// # Errors
///
/// Returns an error if no suitable user configuration directory can be found.
pub fn get_host_user_config_dir() -> Result<PathBuf> {
    let root =
        xdg_or_platform_dir("XDG_CONFIG_HOME", dirs::config_dir, |home| {
            home.join(".config")
        })?;
    Ok(root.join("zoi"))
}

/// Returns Zoi's user data directory according to the XDG Base Directory
/// specification.
///
/// # Errors
///
/// Returns an error if no suitable user data directory can be found.
pub fn get_user_data_dir() -> Result<PathBuf> {
    Ok(crate::sysroot::apply_sysroot(get_host_user_data_dir()?))
}

/// Returns the invoking user's Zoi data directory on the host, ignoring any
/// sysroot.
///
/// While building into a sysroot (`zoi system distro build`, `--root`,
/// `--pure`) every other path is redirected into the target. This one is
/// not, so the host's synced registry can be found to bootstrap a target
/// that has none yet.
///
/// # Errors
///
/// Returns an error if no suitable user data directory can be found.
pub fn get_host_user_data_dir() -> Result<PathBuf> {
    let root =
        xdg_or_platform_dir("XDG_DATA_HOME", dirs::data_local_dir, |home| {
            home.join(".local/share")
        })?;
    Ok(root.join("zoi"))
}

/// Returns Zoi's user cache directory according to the XDG Base Directory
/// specification.
///
/// # Errors
///
/// Returns an error if no suitable user cache directory can be found.
pub fn get_user_cache_dir() -> Result<PathBuf> {
    if root_uses_system_dirs() {
        return Ok(get_system_cache_dir());
    }
    Ok(crate::sysroot::apply_sysroot(get_host_user_cache_dir()?))
}

/// Returns the invoking user's Zoi cache directory on the host, ignoring any
/// sysroot.
///
/// # Errors
///
/// Returns an error if no suitable user cache directory can be found.
pub fn get_host_user_cache_dir() -> Result<PathBuf> {
    let root =
        xdg_or_platform_dir("XDG_CACHE_HOME", dirs::cache_dir, |home| {
            home.join(".cache")
        })?;
    Ok(root.join("zoi"))
}

/// Returns Zoi's user state directory, honoring `XDG_STATE_HOME` first.
///
/// As root it is the system state directory instead (see
/// [`root_uses_system_dirs`]).
///
/// # Errors
///
/// Returns an error if no suitable user state directory can be found.
pub fn get_user_state_dir() -> Result<PathBuf> {
    if root_uses_system_dirs() {
        return Ok(get_system_state_dir());
    }
    let root =
        xdg_or_platform_dir("XDG_STATE_HOME", dirs::data_local_dir, |home| {
            home.join(".local/state")
        })?;
    Ok(crate::sysroot::apply_sysroot(root.join("zoi")))
}

/// Whether Zoi keeps its cache and state in the system directories
/// ([`get_system_cache_dir`], [`get_system_state_dir`]) instead of a home
/// directory: when it runs as root, including under `sudo`. Root's install
/// record, store lock, pins and history are then shared by every root
/// invocation, and no root-owned file lands in a home directory (under
/// `sudo`, the invoking user's, which [`get_user_home`] resolves to). `HOME`
/// and the XDG variables are not consulted, so `sudo -E` cannot point root
/// back into a user's home either.
///
/// Zoi's own test suite (`ZOI_TEST`), which CI runs as root, keeps each
/// test's state, and the archives it downloads or caches, under its own
/// `HOME` instead.
pub(crate) fn root_uses_system_dirs() -> bool {
    is_effective_root() && std::env::var_os("ZOI_TEST").is_none()
}

/// Returns the system state directory, where Zoi keeps its state when run
/// as root: `/var/lib/zoi/state` on Linux (inside the sysroot, if one is
/// active).
#[must_use]
pub fn get_system_state_dir() -> PathBuf {
    get_system_data_dir().join("state")
}

/// Resolves an XDG directory, falling back to the native platform convention.
fn xdg_or_platform_dir(
    variable: &str,
    platform_dir: impl FnOnce() -> Option<PathBuf>,
    unix_fallback: impl FnOnce(PathBuf) -> PathBuf
) -> Result<PathBuf> {
    if let Some(path) =
        std::env::var_os(variable).filter(|path| !path.is_empty())
    {
        let path = PathBuf::from(path);
        if path.is_absolute() {
            return Ok(path);
        }
    }
    // Windows has its own directories for these whatever the environment
    // says: Zoi's test suite, which gives each test a home, goes by that.
    let by_home = if cfg!(windows) {
        std::env::var_os("ZOI_TEST").is_some()
    } else {
        cfg!(unix) && !cfg!(target_os = "macos")
    };
    if by_home {
        return get_user_home()
            .map(unix_fallback)
            .ok_or_else(|| anyhow!("Could not find home directory."));
    }
    platform_dir()
        .ok_or_else(|| anyhow!("Could not determine platform directory."))
}

/// Returns the directory used for user-installed command shims.
///
/// On Unix this is the conventional user bin directory (`~/.local/bin`) so
/// shims are immediately available on most distributions without extra PATH
/// configuration. Other platforms keep a dedicated directory inside Zoi's
/// data location.
///
/// # Errors
///
/// Returns an error if the home directory cannot be determined.
pub fn get_user_bin_dir() -> Result<PathBuf> {
    #[cfg(unix)]
    {
        let home = get_user_home()
            .ok_or_else(|| anyhow!("Could not find home directory."))?;
        Ok(crate::sysroot::apply_sysroot(
            home.join(".local").join("bin")
        ))
    }
    #[cfg(not(unix))]
    {
        Ok(get_user_data_dir()?.join("pkgs").join("bin"))
    }
}

/// Returns the directory used for system-wide command shims.
///
/// On Linux this follows the distro convention of `/usr/bin`. On macOS the
/// SIP-protected `/usr/bin` cannot be written to, so `/usr/local/bin` is used
/// instead. Windows keeps a dedicated directory below `ProgramData`.
#[must_use]
pub fn get_system_bin_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        return get_system_data_dir().join("pkgs").join("bin");
    }
    let path = if cfg!(target_os = "macos") {
        PathBuf::from("/usr/local/bin")
    } else {
        PathBuf::from("/usr/bin")
    };
    crate::sysroot::apply_sysroot(path)
}

/// Returns the user's home directory as seen in the target root: the home
/// directory of the invoking user ([`get_user_home`]) inside the sysroot,
/// when one is set. `${usrhome}` files, user shims and user completions all
/// land here, so a `--root` install never writes into the host's home.
#[must_use]
pub fn get_target_user_home() -> Option<PathBuf> {
    get_user_home().map(crate::sysroot::apply_sysroot)
}

/// Returns the directory used for user shell-completion files of `shell`:
/// one the shell reads by itself where there is such a directory.
///
/// - bash: `$XDG_DATA_HOME/bash-completion/completions` (bash-completion's user
///   directory)
/// - fish: `$XDG_DATA_HOME/fish/vendor_completions.d`
/// - others (zsh, elvish, ...): Zoi's own `pkgs/shell/<shell>` in its data
///   directory; zsh needs it in `$fpath` (`zoi shell zsh` prints the line).
///
/// # Errors
///
/// Returns an error if the user data directory cannot be determined.
pub fn get_user_completions_dir(shell: &str) -> Result<PathBuf> {
    let data_home = || -> Result<PathBuf> {
        // On macOS too: bash-completion and fish look there, not in
        // `~/Library`.
        let root = xdg_or_platform_dir(
            "XDG_DATA_HOME",
            || get_user_home().map(|home| home.join(".local/share")),
            |home| home.join(".local/share")
        )?;
        Ok(crate::sysroot::apply_sysroot(root))
    };
    if cfg!(unix) {
        match shell {
            "bash" => {
                return Ok(data_home()?
                    .join("bash-completion")
                    .join("completions"));
            }
            "fish" => {
                return Ok(data_home()?
                    .join("fish")
                    .join("vendor_completions.d"));
            }
            _ => {}
        }
    }
    Ok(get_user_data_dir()?.join("pkgs").join("shell").join(shell))
}

/// Returns the directory used for system-wide shell-completion files of
/// `shell`, inside the sysroot when one is set: the shells' own vendor
/// directories (`/usr/share/bash-completion/completions`,
/// `/usr/share/zsh/site-functions`, `/usr/share/fish/vendor_completions.d`,
/// `/usr/share/elvish/lib`), and `<zoi completions>/<shell>` for any other
/// shell (`/usr/share/zoi/completions` on `ZoiOS`, `/usr/local/share/...`
/// elsewhere).
#[must_use]
pub fn get_system_completions_dir(shell: &str) -> PathBuf {
    if cfg!(target_os = "windows") {
        return get_system_data_dir().join("pkgs").join("shell").join(shell);
    }
    let path = match shell {
        "bash" => PathBuf::from("/usr/share/bash-completion/completions"),
        "zsh" => PathBuf::from("/usr/share/zsh/site-functions"),
        "fish" => PathBuf::from("/usr/share/fish/vendor_completions.d"),
        "elvish" => PathBuf::from("/usr/share/elvish/lib"),
        _ => system_completions_root().join(shell)
    };
    crate::sysroot::apply_sysroot(path)
}

/// Where completions of shells without a vendor directory go system-wide
/// (`<root>/<shell>`), before the sysroot.
fn system_completions_root() -> PathBuf {
    if is_zoios() {
        PathBuf::from("/usr/share/zoi/completions")
    } else {
        PathBuf::from("/usr/local/share/zoi/completions")
    }
}

/// Returns the directory a package's shell completions for `shell` are
/// linked into in `scope` (see [`get_user_completions_dir`] and
/// [`get_system_completions_dir`]); a project keeps them in
/// `.zoi/pkgs/shell/<shell>`.
///
/// # Errors
///
/// Returns an error if the user data or current directory cannot be
/// determined.
pub fn get_completions_dir(
    scope: crate::types::Scope,
    shell: &str
) -> Result<PathBuf> {
    match scope {
        crate::types::Scope::User => get_user_completions_dir(shell),
        crate::types::Scope::System => Ok(get_system_completions_dir(shell)),
        crate::types::Scope::Project => Ok(current_dir()?
            .join(".zoi")
            .join("pkgs")
            .join("shell")
            .join(shell))
    }
}

/// The directories below which there are only files of packages, relative to
/// the system root.
pub const PACKAGE_DIR_ROOTS: [&str; 7] = [
    "usr/include",
    "usr/lib",
    "usr/lib64",
    "usr/libexec",
    "usr/share",
    "usr/src",
    "opt"
];

/// Whether `dir` is a directory with nothing in it.
#[must_use]
pub fn is_empty_dir(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

/// Removes the directories that removing the installed file `path` left empty:
/// its own, then the one above, and so on, until one `stays`, which is asked
/// about empty ones.
///
/// Only those inside [`PACKAGE_DIR_ROOTS`] go, never these themselves: an
/// empty directory elsewhere may be there on purpose (`/etc/sudoers.d`,
/// `/var/lib/...`), and one in a home directory may be the user's. There, the
/// ones packages made are in their manifests.
pub fn remove_empty_package_dirs(
    path: &Path,
    mut stays: impl FnMut(&Path) -> bool
) {
    let root = crate::sysroot::apply_sysroot(PathBuf::from("/"));
    let roots = PACKAGE_DIR_ROOTS.map(|dir| root.join(dir));
    for dir in path.ancestors().skip(1) {
        let inside = roots
            .iter()
            .any(|root| dir != root && dir.starts_with(root));
        if !inside
            || !is_empty_dir(dir)
            || stays(dir)
            || fs::remove_dir(dir).is_err()
        {
            return;
        }
    }
}

/// `path` with `/` between its parts, the form archives and records store
/// paths in.
///
/// Only Windows separates the parts with `\`. Elsewhere it is an ordinary
/// character of a file name, as in systemd's
/// `system-systemd\x2dcryptsetup.slice`, and must stay.
#[must_use]
pub fn with_forward_slashes(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

/// The form a path a package installs is recorded in (`installed_files`, the
/// file index): `${usrroot}/...` for a path in the (sys)root in system
/// scope, `${usrhome}/...` for one in the user's home, otherwise the
/// absolute path.
#[must_use]
pub fn tracked_path(path: &Path, scope: crate::types::Scope) -> String {
    let rel = |base: &Path| {
        path.strip_prefix(base)
            .ok()
            .map(|r| with_forward_slashes(&r.to_string_lossy()))
    };
    if scope == crate::types::Scope::System
        && let Some(r) = rel(&crate::sysroot::apply_sysroot(PathBuf::from("/")))
    {
        return format!("${{usrroot}}/{r}");
    }
    if let Some(home) = get_target_user_home()
        && let Some(r) = rel(&home)
    {
        return format!("${{usrhome}}/{r}");
    }
    path.to_string_lossy().into_owned()
}

/// The executable a shim links to: this Zoi (`current_exe`), or, while
/// installing into a sysroot, the target's own `/usr/bin/zoi`, since the
/// host's executable does not exist once the target is booted.
///
/// # Errors
///
/// Returns an error if the current executable cannot be determined.
pub fn shim_target() -> std::io::Result<PathBuf> {
    if crate::sysroot::get_sysroot().is_some() {
        return Ok(PathBuf::from("/usr/bin/zoi"));
    }
    std::env::current_exe()
}

/// Zoi's directory for the whole machine on Windows. In Zoi's test suite
/// (`ZOI_TEST`), whose tests run at the same time, it is in the test's home.
pub(crate) fn program_data_dir() -> PathBuf {
    if std::env::var_os("ZOI_TEST").is_some()
        && let Some(home) = get_user_home()
    {
        return home.join("ProgramData").join("zoi");
    }
    PathBuf::from("C:\\ProgramData\\zoi")
}

/// Returns the platform-native directory for system-wide Zoi data.
pub fn get_system_data_dir() -> PathBuf {
    if cfg!(target_os = "windows") && crate::sysroot::get_sysroot().is_some() {
        return crate::sysroot::apply_sysroot("C:\\ProgramData\\zoi");
    }
    crate::sysroot::apply_sysroot(get_host_system_data_dir())
}

/// The host's system data directory, ignoring any sysroot: where `zoi sync`
/// run as root on the host writes, while a target root is being built.
#[must_use]
pub fn get_host_system_data_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        program_data_dir()
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/zoi")
    } else {
        PathBuf::from("/var/lib/zoi")
    }
}

/// Returns the platform-native directory for system-wide Zoi configuration.
pub fn get_system_config_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        return get_system_data_dir();
    }
    crate::sysroot::apply_sysroot(get_host_system_config_dir())
}

/// The host's system configuration directory, ignoring any sysroot.
#[must_use]
pub fn get_host_system_config_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        get_host_system_data_dir()
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/zoi")
    } else {
        PathBuf::from("/etc/zoi")
    }
}

/// Returns the platform-native directory for system-wide Zoi cache files.
pub fn get_system_cache_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        return get_system_data_dir().join("cache");
    }
    let path = if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Caches/zoi")
    } else {
        PathBuf::from("/var/cache/zoi")
    };
    crate::sysroot::apply_sysroot(path)
}

/// Whether an environment variable's name looks like it holds a secret:
/// `*KEY*`, `*TOKEN*`, `*SECRET*`, `*PASSWORD*`, `*PASSWD*`, `*_PASS`,
/// `*CREDENTIAL*`, `*_DSN`, `GPG_*`, `CI_JOB_*` and `CI_*_PASSWORD`
/// (case-insensitive).
///
/// Package builds never see such variables: a build script (an upstream
/// `configure`, a makefile) is not trusted with the builder's signing key
/// or CI tokens. Values a build needs are given to it explicitly instead
/// (`cmd(..., { env = ... })`). This is defence in depth, not a sandbox: a
/// build running as the same user can still read its parent's environment
/// through `/proc`, so secrets should not sit in the environment of a build
/// at all.
#[must_use]
pub fn is_secret_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
        .iter()
        .any(|word| upper.contains(word))
        || upper.ends_with("_PASS")
        || upper.ends_with("_DSN")
        || upper.starts_with("GPG_")
        || upper.starts_with("CI_JOB_")
}

/// The scope whose registry databases Zoi syncs and reads by default.
///
/// System scope when running as root or on a sysroot (`--root`, `zoi system
/// distro build`): the registries a system install uses belong to the
/// system, not to whoever ran `sudo`. User scope otherwise. `zoi sync` writes
/// and package resolution reads the same place, so a sync is always what the
/// next install sees. Zoi's own test suite (`ZOI_TEST`) keeps to its own
/// `HOME` as root too.
#[must_use]
pub fn default_db_scope() -> crate::types::Scope {
    if (is_admin() && std::env::var_os("ZOI_TEST").is_none())
        || crate::sysroot::get_sysroot().is_some()
    {
        crate::types::Scope::System
    } else {
        crate::types::Scope::User
    }
}

/// The database root set in this process (an offline package set's, see
/// [`set_db_dir_override`]).
fn db_dir_override_store() -> &'static std::sync::RwLock<Option<PathBuf>> {
    static STORE: std::sync::OnceLock<std::sync::RwLock<Option<PathBuf>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::RwLock::new(None))
}

/// Makes `dir` the database of registries every resolution and sync in this
/// process uses, as `ZOI_DB_DIR` does, but exclusively: no other database
/// is fallen back to (see [`db_dir_is_exclusive`]). `None` clears it.
///
/// What is installed is recorded where it is without this: `dir` can be a
/// temporary one.
pub fn set_db_dir_override(dir: Option<PathBuf>) {
    if let Ok(mut guard) = db_dir_override_store().write() {
        *guard = dir;
    }
}

/// Whether the database root was set in this process
/// ([`set_db_dir_override`]): resolution then finds registries there only.
#[must_use]
pub fn db_dir_is_exclusive() -> bool {
    db_dir_override_store().read().is_ok_and(|g| g.is_some())
}

/// The database root that overrides the scope's: the one set in this
/// process, else `ZOI_DB_DIR` when it is set and not empty.
#[must_use]
pub fn db_dir_override() -> Option<PathBuf> {
    if let Some(dir) =
        db_dir_override_store().read().ok().and_then(|g| g.clone())
    {
        return Some(dir);
    }
    db_dir_from_env()
}

/// The database root `ZOI_DB_DIR` names, when it is set and not empty.
#[must_use]
pub fn db_dir_from_env() -> Option<PathBuf> {
    std::env::var_os("ZOI_DB_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// Returns the root directory for the package database.
///
/// # Errors
///
/// Returns an error if the home directory cannot be determined.
pub fn get_db_root() -> Result<std::path::PathBuf> {
    if let Some(path) = db_dir_override() {
        return Ok(path);
    }
    get_db_base_dir(default_db_scope())
}

/// Whether the registry `handle` was synced into the database root `root`.
fn has_lists(root: &Path, handle: &str) -> bool {
    let tree = root.join(handle);
    ["repo.yaml", ".git", "packages.json"]
        .iter()
        .any(|name| tree.join(name).exists())
}

/// The system's database root. In Zoi's own tests it is the one that
/// `ZOI_TEST_SYSTEM_DB_DIR` names, if any: never the computer's.
fn system_lists_root() -> Option<PathBuf> {
    if std::env::var_os("ZOI_TEST").is_some() {
        return std::env::var_os("ZOI_TEST_SYSTEM_DB_DIR").map(PathBuf::from);
    }
    get_db_base_dir(crate::types::Scope::System).ok()
}

/// The system's database root, when the lists of the registry `handle` (its
/// index, and its recipes and `repo.yaml` beside that) are to be read there
/// instead of in `root`: a user who has not synced them, as on a new system,
/// sees what the system offers. They can only be read.
///
/// `None` when they were synced into `root` (a project's database, say) or for
/// the user, when the system does not have them either, and where only one
/// database counts: with `ZOI_DB_DIR`, for root and in a sysroot. Not on
/// Windows, where every user could make the system's directory.
#[must_use]
pub fn system_lists(root: &Path, handle: &str) -> Option<PathBuf> {
    if cfg!(windows)
        || has_lists(root, handle)
        || db_dir_override().is_some()
        || default_db_scope() != crate::types::Scope::User
        || validate_registry_handle(handle).is_err()
    {
        return None;
    }
    let own = get_db_base_dir(crate::types::Scope::User).ok()?;
    if has_lists(&own, handle) {
        return None;
    }
    system_lists_root().filter(|system| {
        has_lists(system, handle)
            && system.join(format!("{handle}.db")).is_file()
    })
}

/// The database root the lists of the registry `handle` are read from:
/// [`get_db_root`], or the system's (see [`system_lists`]).
///
/// # Errors
///
/// Returns an error if the home directory cannot be determined.
pub fn lists_root(handle: &str) -> Result<PathBuf> {
    let root = get_db_root()?;
    Ok(system_lists(&root, handle).unwrap_or(root))
}

/// Returns the root directory of the package store for a given scope.
///
/// Store Locations:
/// - `User`: `$XDG_DATA_HOME/zoi/pkgs/store/`, or the native fallback.
/// - `System`: `/var/lib/zoi/pkgs/store/` (Linux) or
///   `C:\ProgramData\zoi\pkgs\store` (Windows)
/// - `Project`: `./.zoi/pkgs/store/` (Relative to current project root)
///
/// # Errors
///
/// Returns an error if the home directory or current directory cannot be
/// determined.
pub fn get_store_base_dir(scope: crate::types::Scope) -> Result<PathBuf> {
    match scope {
        crate::types::Scope::User => {
            Ok(get_user_data_dir()?.join("pkgs").join("store"))
        }
        crate::types::Scope::System => {
            Ok(get_system_data_dir().join("pkgs").join("store"))
        }
        crate::types::Scope::Project => {
            let current_dir = current_dir()?;
            Ok(current_dir.join(".zoi").join("pkgs").join("store"))
        }
    }
}

/// The directory Zoi was started in; `None` when it was deleted since, for
/// what only looks whether there is a project in it.
///
/// # Errors
///
/// Returns an error if it cannot be determined for another reason.
pub fn current_dir_if_any() -> Result<Option<PathBuf>> {
    match std::env::current_dir() {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("The current directory is not known: {e}"))
    }
}

/// The directory Zoi was started in, for what cannot do without it.
///
/// # Errors
///
/// Returns an error that says so if it was deleted, or if it cannot be
/// determined for another reason.
pub fn current_dir() -> Result<PathBuf> {
    current_dir_if_any()?.ok_or_else(|| {
        anyhow!(
            "The current directory no longer exists. Go to another one with \
             'cd', and try again."
        )
    })
}

/// Whether nothing can be in `scope`: that of the project in a directory
/// that was deleted. What goes over all scopes leaves it out.
#[must_use]
pub fn has_no_place(scope: crate::types::Scope) -> bool {
    scope == crate::types::Scope::Project
        && matches!(current_dir_if_any(), Ok(None))
}

/// Returns the root directory of the package database for a given scope.
///
/// # Errors
///
/// Returns an error if the home directory or current directory cannot be
/// determined.
pub fn get_db_base_dir(scope: crate::types::Scope) -> Result<PathBuf> {
    match scope {
        crate::types::Scope::User => {
            Ok(get_user_data_dir()?.join("pkgs").join("db"))
        }
        crate::types::Scope::System => {
            Ok(get_system_data_dir().join("pkgs").join("db"))
        }
        crate::types::Scope::Project => {
            let current_dir = current_dir()?;
            Ok(current_dir.join(".zoi").join("pkgs").join("db"))
        }
    }
}

/// Returns the root directory for Git repositories for a given scope.
///
/// # Errors
///
/// Returns an error if the home directory or current directory cannot be
/// determined.
pub fn get_git_base_dir(scope: crate::types::Scope) -> Result<PathBuf> {
    match scope {
        crate::types::Scope::User => {
            Ok(get_user_data_dir()?.join("pkgs").join("git"))
        }
        crate::types::Scope::System => {
            Ok(get_system_data_dir().join("pkgs").join("git"))
        }
        crate::types::Scope::Project => {
            let current_dir = current_dir()?;
            Ok(current_dir.join(".zoi").join("pkgs").join("git"))
        }
    }
}

/// Generates a unique, origin-aware ID for a package.
///
/// This ID prevents collisions between packages with the same name that reside
/// in different registries or repository tiers.
///
/// ID Format: `#{registry-handle}@{repo-path}/{package-name}`
/// Hashed Result: First 32 characters of the SHA-512 hash of the ID string.
pub fn generate_package_id(
    registry_handle: &str,
    repo_path: &str,
    package_name: &str
) -> String {
    let format_string =
        format!("#{registry_handle}@{repo_path}/{package_name}");
    let mut hasher = Sha512::new();
    hasher.update(format_string.as_bytes());
    let result = hasher.finalize();
    let hex_string = hex::encode(result);
    hex_string[..32].to_string()
}

/// Generates a unique ID for a package including its version.
pub fn generate_versioned_package_id(
    registry_handle: &str,
    repo_path: &str,
    package_name: &str,
    version: &str
) -> String {
    let format_string =
        format!("#{registry_handle}@{repo_path}/{package_name}@{version}");
    let mut hasher = Sha512::new();
    hasher.update(format_string.as_bytes());
    let result = hasher.finalize();
    let hex_string = hex::encode(result);
    hex_string[..32].to_string()
}

/// Creates the directory name for the package in the store.
/// Format: `{hash}-{name}`
pub fn get_package_dir_name(package_id: &str, package_name: &str) -> String {
    format!("{package_id}-{package_name}")
}

/// Recursively copies all files and subdirectories from source to destination.
///
/// # Errors
///
/// Returns an error if the directory creation or file copy operation fails.
pub fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    let src = if src.as_os_str().is_empty() {
        Path::new(".")
    } else {
        src
    };
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &dst.join(entry.file_name()))?;
        } else if ty.is_symlink() {
            let target = fs::read_link(entry.path())?;
            let destination = dst.join(entry.file_name());
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, destination)?;
            #[cfg(windows)]
            {
                if target.is_dir() {
                    std::os::windows::fs::symlink_dir(target, destination)?;
                } else {
                    std::os::windows::fs::symlink_file(target, destination)?;
                }
            }
        } else {
            let dest_file = dst.join(entry.file_name());
            fs::copy(entry.path(), &dest_file)?;
            // The modification time too, so make does not take a copied
            // source tree's generated files for stale.
            if let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
            {
                let _ = set_modified(&dest_file, mtime);
            }
        }
    }
    Ok(())
}

/// Performs a jittered exponential backoff sleep.
///
/// Used during network retries to prevent thundering herd problems and
/// improve reliability on unstable connections.
pub fn retry_backoff_sleep(attempt: u32) {
    std::thread::sleep(retry_backoff(attempt));
}

/// How long [`retry_backoff_sleep`] waits before the attempt after `attempt`.
pub(crate) fn retry_backoff(attempt: u32) -> Duration {
    let base_ms = 500u64.saturating_mul(1u64 << (attempt.saturating_sub(1)));
    let jitter = u64::from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .subsec_millis()
            % 200
    );
    Duration::from_millis((base_ms + jitter).min(8000))
}

/// Retrieves information about the current Linux distribution from
/// `/etc/os-release`.
///
/// Falls back to `/usr/lib/os-release`, as os-release(5) specifies, and last
/// to the temporary marker `zoi system distro build` writes into a target
/// before its packages provide a real os-release.
///
/// Each file's parsed contents are cached for the run while the file is
/// unchanged (see [`FileCache`]): every recipe evaluation asks for them.
pub fn get_linux_distribution_info() -> Option<HashMap<String, String>> {
    /// Parsed os-release files (`None`: unreadable), by path.
    static OS_RELEASE: FileCache<Option<HashMap<String, String>>> =
        FileCache::new();
    let info = [
        "/etc/os-release",
        "/usr/lib/os-release",
        "/etc/zoi/bootstrap-os-release"
    ]
    .into_iter()
    .find_map(|path| {
        let path = crate::sysroot::apply_sysroot(path);
        OS_RELEASE
            .get_or_load(&path, || {
                Ok::<_, std::convert::Infallible>(
                    fs::read_to_string(&path)
                        .ok()
                        .map(|contents| parse_os_release(&contents))
                )
            })
            .unwrap_or_default()
    })?;
    if info.is_empty() { None } else { Some(info) }
}

/// The os-release file of the system under `root`, parsed: its
/// `/etc/os-release`, else `/usr/lib/os-release`. `None` when it has
/// neither.
#[must_use]
pub fn os_release_in(root: &Path) -> Option<HashMap<String, String>> {
    ["etc/os-release", "usr/lib/os-release"]
        .iter()
        .find_map(|path| fs::read_to_string(root.join(path)).ok())
        .map(|text| parse_os_release(&text))
}

/// The `KEY=value` pairs of an os-release file, without the quotes and
/// backslashes the shell would remove.
#[must_use]
pub fn parse_os_release(contents: &str) -> HashMap<String, String> {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| !key.is_empty())
        .map(|(key, value)| (key.to_string(), unquote_os_release(value)))
        .collect()
}

/// A value of an os-release file, unquoted.
fn unquote_os_release(value: &str) -> String {
    let quoted_with = |quote: char| {
        value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
    };
    if let Some(literal) = quoted_with('\'') {
        return literal.to_string();
    }
    let mut out = String::new();
    let mut chars = quoted_with('"').unwrap_or(value).chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(&next) if c == '\\' && "\"\\$`".contains(next) => {
                out.push(next);
                chars.next();
            }
            _ => out.push(c)
        }
    }
    out
}

/// Detects the general family of a Linux distribution (e.g. "debian", "arch",
/// "fedora").
///
/// This is used to map specific distributions to their primary package manager
/// and standard filesystem locations.
///
/// Strategy:
/// - `ID_LIKE` Check: We first check the `ID_LIKE` field in `/etc/os-release`.
///   This is the most reliable way to identify derivatives (e.g. Ubuntu is
///   `debian`).
/// - Direct ID Match: If `ID_LIKE` is missing, we fall back to the primary
///   `ID`.
/// - Normalization: We group similar distros under a common "family" key to
///   simplify downstream logic (e.g. Rocky, Alma, and `CentOS` all map to
///   `fedora` because they share the DNF/RPM ecosystem).
pub fn get_linux_distro_family() -> Option<String> {
    if is_zoios() {
        return Some("zoios".to_string());
    }
    if let Some(info) = get_linux_distribution_info() {
        if let Some(id_like) = info.get("ID_LIKE") {
            let families: Vec<&str> = id_like.split_whitespace().collect();
            if families.contains(&"debian") {
                return Some("debian".to_string());
            }
            if families.contains(&"arch") {
                return Some("arch".to_string());
            }
            if families.contains(&"fedora") {
                return Some("fedora".to_string());
            }
            if families.contains(&"rhel") {
                return Some("fedora".to_string());
            }
            if families.contains(&"suse") {
                return Some("suse".to_string());
            }
            if families.contains(&"gentoo") {
                return Some("gentoo".to_string());
            }
        }
        if let Some(id) = info.get("ID") {
            return match id.as_str() {
                "debian" | "ubuntu" | "linuxmint" | "pop" | "kali"
                | "kubuntu" | "lubuntu" | "xubuntu" | "zorin"
                | "elementary" => Some("debian".to_string()),
                "arch" | "manjaro" | "cachyos" | "endeavouros" | "garuda" => {
                    Some("arch".to_string())
                }
                "fedora" | "centos" | "rhel" | "rocky" | "almalinux" => {
                    Some("fedora".to_string())
                }
                "opensuse" | "opensuse-tumbleweed" | "opensuse-leap" => {
                    Some("suse".to_string())
                }
                "gentoo" => Some("gentoo".to_string()),
                "alpine" => Some("alpine".to_string()),
                "void" => Some("void".to_string()),
                "solus" => Some("solus".to_string()),
                "guix" => Some("guix".to_string()),
                "nixos" => Some("nixos".to_string()),
                _ => None
            };
        }
    }
    None
}

/// Returns the ID of the current Linux distribution (e.g. "debian", "fedora").
pub fn get_linux_distribution() -> Option<String> {
    get_linux_distribution_info().and_then(|info| info.get("ID").cloned())
}

/// Returns true if the current system is a ZoiOS-based distribution: its
/// `os-release` has `zoios` as `ID` or in `ID_LIKE` (as Parlex Linux's).
pub fn is_zoios() -> bool {
    get_linux_distribution_info().is_some_and(|info| names_zoios(&info))
}

/// Whether the fields of an `os-release` are those of a ZoiOS-based
/// distribution (see [`is_zoios`]).
#[must_use]
pub(crate) fn names_zoios(info: &HashMap<String, String>) -> bool {
    info.get("ID").is_some_and(|id| id == "zoios")
        || info
            .get("ID_LIKE")
            .is_some_and(|like| like.split_whitespace().any(|s| s == "zoios"))
}

/// Resolves the default installation scope based on the current environment.
///
/// A `zoi.lua` in the current directory selects the project scope. This
/// does not evaluate the file, so it cannot see `project.config.local`;
/// callers that can evaluate it use `zoi_project::config::
/// resolve_fallback_scope`, which falls back to [`resolve_global_scope`]
/// for a project that sets `local = false`.
pub fn resolve_fallback_scope() -> crate::types::Scope {
    if std::path::Path::new("zoi.lua").exists() {
        crate::types::Scope::Project
    } else {
        resolve_global_scope()
    }
}

/// The scope packages go to outside a project: the system on `ZoiOS`, the
/// user elsewhere.
pub fn resolve_global_scope() -> crate::types::Scope {
    if is_zoios() {
        crate::types::Scope::System
    } else {
        crate::types::Scope::User
    }
}

/// Returns the name of the current desktop environment (e.g. "gnome", "kde").
pub fn get_desktop_environment() -> Option<String> {
    if cfg!(target_os = "windows") {
        return Some("windows".to_string());
    }
    if let Ok(de) = std::env::var("XDG_CURRENT_DESKTOP")
        && !de.is_empty()
    {
        return Some(de.to_lowercase());
    }
    if let Ok(ds) = std::env::var("DESKTOP_SESSION")
        && !ds.is_empty()
    {
        return Some(ds.to_lowercase());
    }
    None
}

/// Returns the name of the current display server (e.g. "wayland", "x11").
pub fn get_display_server() -> Option<String> {
    if cfg!(target_os = "windows") {
        return Some("windows".to_string());
    }
    if cfg!(target_os = "macos") {
        return Some("quartz".to_string());
    }
    if let Ok(st) = std::env::var("XDG_SESSION_TYPE")
        && !st.is_empty()
    {
        return Some(st.to_lowercase());
    }
    None
}

/// Returns the version of the operating system kernel.
///
/// A fact about the host machine, probed once per process: Lua package
/// environments expose it as `SYSTEM.*`, and resolving dependencies creates
/// hundreds of them.
pub fn get_kernel_version() -> Option<String> {
    static CACHED: OnceLock<Option<String>> = OnceLock::new();
    CACHED.get_or_init(detect_kernel_version).clone()
}

/// Probes for [`get_kernel_version`].
fn detect_kernel_version() -> Option<String> {
    // What `uname -r` says, without starting it.
    if cfg!(target_os = "linux")
        && let Ok(release) = fs::read_to_string("/proc/sys/kernel/osrelease")
    {
        return Some(release.trim().to_string());
    }
    if cfg!(unix) {
        let output = Command::new("uname").arg("-r").output().ok()?;
        if output.status.success() {
            return Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            );
        }
    } else if cfg!(target_os = "windows") {
        let output = Command::new("pwsh")
            .arg("-Command")
            .arg("(Get-CimInstance Win32_OperatingSystem).Version")
            .output()
            .ok()?;
        if output.status.success() {
            return Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            );
        }
    }
    None
}

/// Returns the name of the system's init system (e.g. "systemd", "openrc").
pub fn get_init_system() -> Option<String> {
    if let Ok(val) = std::env::var("ZOI_INIT") {
        return Some(val.to_lowercase());
    }

    let run_systemd =
        crate::sysroot::apply_sysroot(PathBuf::from("/run/systemd/system"));
    if run_systemd.exists() {
        return Some("systemd".to_string());
    }

    let run_openrc =
        crate::sysroot::apply_sysroot(PathBuf::from("/run/openrc"));
    if run_openrc.exists() {
        return Some("openrc".to_string());
    }

    let sbin_init = crate::sysroot::apply_sysroot(PathBuf::from("/sbin/init"));
    if let Ok(target) = std::fs::read_link(&sbin_init) {
        let target_str = target.to_string_lossy();
        if target_str.contains("systemd") {
            return Some("systemd".to_string());
        } else if target_str.contains("openrc") {
            return Some("openrc".to_string());
        } else if target_str.contains("busybox") {
            return Some("busybox".to_string());
        }
    }

    None
}

/// Returns the name of the available privilege escalation tool (e.g. "sudo",
/// "doas").
pub fn get_privilege_escalator() -> Option<String> {
    if command_exists("sudo") {
        Some("sudo".to_string())
    } else if command_exists("doas") {
        Some("doas".to_string())
    } else {
        None
    }
}

/// Returns the version of the current distribution.
pub fn get_distro_version() -> Option<String> {
    if let Some(info) = get_linux_distribution_info()
        && let Some(vid) = info.get("VERSION_ID")
    {
        return Some(vid.clone());
    }
    if cfg!(target_os = "macos") {
        let output = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()?;
        if output.status.success() {
            return Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            );
        }
    } else if cfg!(target_os = "windows") {
        let output = Command::new("pwsh")
            .arg("-Command")
            .arg("(Get-CimInstance Win32_OperatingSystem).Version")
            .output()
            .ok()?;
        if output.status.success() {
            return Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            );
        }
    }
    None
}

/// Returns a short description of the system's CPU.
///
/// A fact about the host machine, probed once per process: Lua package
/// environments expose it as `SYSTEM.*`, and resolving dependencies creates
/// hundreds of them.
pub fn get_cpu_info() -> Option<String> {
    static CACHED: OnceLock<Option<String>> = OnceLock::new();
    CACHED.get_or_init(detect_cpu_info).clone()
}

/// Probes for [`get_cpu_info`].
fn detect_cpu_info() -> Option<String> {
    if cfg!(target_os = "linux") {
        if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
            for line in cpuinfo.lines() {
                if line.starts_with("model name")
                    && let Some((_, model)) = line.split_once(':')
                {
                    return Some(model.trim().to_string());
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        let output = Command::new("sysctl")
            .arg("-n")
            .arg("machdep.cpu.brand_string")
            .output()
            .ok()?;
        if output.status.success() {
            return Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            );
        }
    } else if cfg!(target_os = "windows") {
        let output = Command::new("pwsh")
            .arg("-Command")
            .arg("(Get-CimInstance Win32_Processor).Name")
            .output()
            .ok()?;
        if output.status.success() {
            return Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            );
        }
    }
    None
}

/// Returns a short description of the system's GPU.
///
/// A fact about the host machine, probed once per process: Lua package
/// environments expose it as `SYSTEM.*`, and resolving dependencies creates
/// hundreds of them.
pub fn get_gpu_info() -> Option<String> {
    static CACHED: OnceLock<Option<String>> = OnceLock::new();
    CACHED.get_or_init(detect_gpu_info).clone()
}

/// Probes for [`get_gpu_info`].
fn detect_gpu_info() -> Option<String> {
    if cfg!(target_os = "linux") {
        if let Ok(output) = Command::new("lspci").output()
            && output.status.success()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                if (line.contains("VGA compatible controller")
                    || line.contains("3D controller"))
                    && let Some((_, model)) = line.split_once(": ")
                {
                    return Some(model.trim().to_string());
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        let output = Command::new("system_profiler")
            .arg("SPDisplaysDataType")
            .output()
            .ok()?;
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                if line.trim().starts_with("Chipset Model:")
                    && let Some((_, model)) = line.split_once(':')
                {
                    return Some(model.trim().to_string());
                }
            }
        }
    } else if cfg!(target_os = "windows") {
        let output = Command::new("pwsh")
            .arg("-Command")
            .arg("(Get-CimInstance Win32_VideoController).Name")
            .output()
            .ok()?;
        if output.status.success() {
            return Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            );
        }
    }
    None
}

/// Identifies the primary package manager for the current operating system.
///
/// This is used to resolve `native:` dependencies.
pub fn get_native_package_manager() -> Option<String> {
    let os = std::env::consts::OS;
    match os {
        "linux" => get_linux_distro_family()
            .map(|family| {
                match family.as_str() {
                    "debian" => "apt",
                    "arch" => "pacman",
                    "fedora" => "dnf",
                    "suse" => "zypper",
                    "gentoo" => "portage",
                    "alpine" => "apk",
                    "void" => "xbps-install",
                    "solus" => "eopkg",
                    "guix" => "guix",
                    "zoios" => "zoi",
                    "nixos" => "nix",
                    _ => "unknown"
                }
                .to_string()
            })
            .filter(|s| s != "unknown"),
        "macos" => {
            if command_exists("brew") {
                Some("brew".to_string())
            } else if command_exists("port") {
                Some("macports".to_string())
            } else {
                None
            }
        }
        "windows" => {
            if command_exists("scoop") {
                Some("scoop".to_string())
            } else if command_exists("choco") {
                Some("choco".to_string())
            } else if command_exists("winget") {
                Some("winget".to_string())
            } else {
                None
            }
        }
        _ => None
    }
}

/// Scans the system for all supported package managers.
///
/// This provides the list of available managers shown in `zoi info` and
/// used to validate `manager:` prefixes in dependency strings. On `ZoiOS`
/// (Parlex and other systems reporting `zoios`), Zoi is the system's own
/// package manager and is listed too; elsewhere it is not.
pub fn get_all_available_package_managers() -> Vec<String> {
    let mut managers = Vec::new();
    if is_zoios() {
        managers.push("zoi".to_string());
    }
    let all_possible_managers = [
        "apt",
        "pacman",
        "yay",
        "paru",
        "pikaur",
        "trizen",
        "dnf",
        "yum",
        "zypper",
        "portage",
        "apk",
        "snap",
        "flatpak",
        "nix",
        "brew",
        "port",
        "scoop",
        "choco",
        "winget",
        "pkg",
        "pkg_add",
        "xbps-install",
        "eopkg",
        "guix",
        "mas"
    ];

    for manager in &all_possible_managers {
        // Portage is the only one whose command has another name.
        let command = if *manager == "portage" {
            "emerge"
        } else {
            manager
        };
        if command_exists(command) {
            managers.push(manager.to_string());
        }
    }
    managers.sort();
    managers.dedup();
    managers
}

/// Formats a byte count into a human-readable string (e.g. "1.24 MiB").
pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.2} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// `duration` as people read it: `42s`, `6m 4s`, `1h 2m`.
#[must_use]
pub fn human_duration(duration: std::time::Duration) -> String {
    let secs = duration.as_secs();
    match (secs / 3600, secs % 3600 / 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m")
    }
}

/// Formats a size difference into a signed human-readable string (e.g. "+50
/// B").
pub fn format_size_diff(diff: i64) -> String {
    if diff == 0 {
        return "0 B".to_string();
    }
    let sign = if diff > 0 { "+" } else { "-" };
    let bytes = diff.unsigned_abs();
    format!("{}{}", sign, format_bytes(bytes))
}

/// Verifies that a given path is "Safe" and doesn't attempt to escape the base
/// directory.
///
/// This is a critical security check against "Path Traversal" attacks in
/// package archives or Lua scripts.
pub fn is_safe_path(base: &Path, path: &Path) -> bool {
    let base_exists = base.exists();
    let base = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return false;
    }

    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                normalized.push(component);
            }
            std::path::Component::CurDir => {}
            std::path::Component::Normal(p) => normalized.push(p),
            std::path::Component::ParentDir => return false
        }
    }
    if !normalized.starts_with(&base) {
        return false;
    }

    if !base_exists {
        return true;
    }

    let mut existing = joined.as_path();
    loop {
        if existing.exists() || existing.is_symlink() {
            return existing
                .canonicalize()
                .is_ok_and(|resolved| resolved.starts_with(&base));
        }
        let Some(parent) = existing.parent() else {
            return false;
        };
        existing = parent;
    }
}

/// Joins a relative path to a base after validating the path.
///
/// # Errors
///
/// Returns an error if `relative` is absolute, contains parent components, or
/// would resolve outside `base`.
pub fn safe_join(base: &Path, relative: &Path) -> Result<PathBuf> {
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::Prefix(_)
                    | std::path::Component::RootDir
            )
        })
        || !is_safe_path(base, relative)
    {
        return Err(anyhow!(
            "Path escapes its base directory: {}",
            relative.display()
        ));
    }
    Ok(base.join(relative))
}

/// Validates a value used as one filesystem path component.
///
/// # Errors
///
/// Returns an error if the value is empty, a dot component, or contains a path
/// separator or a control character.
pub fn validate_path_component(value: &str) -> Result<()> {
    if value.contains('/') {
        return Err(anyhow!("'/' is not allowed in it"));
    }
    validate_relative_name(value)
}

/// Validates a name that is one filesystem path component, or several with
/// `/` between them (`core/python`), so that it stays below the directory it
/// is joined to.
///
/// # Errors
///
/// Returns an error if one of them is empty or a dot component, or contains a
/// backslash or a control character.
pub fn validate_relative_name(value: &str) -> Result<()> {
    if value.contains(char::is_control) {
        return Err(anyhow!("control characters are not allowed in it"));
    }
    if value.contains('\\') {
        return Err(anyhow!("'\\' is not allowed in it"));
    }
    for part in value.split('/') {
        if part.is_empty() {
            return Err(anyhow!("a part of it is empty"));
        }
        if part == "." || part == ".." {
            return Err(anyhow!("'{part}' is not allowed as a part of it"));
        }
    }
    Ok(())
}

/// Reads a file only when its resolved path remains inside `base`.
///
/// # Errors
///
/// Returns an error if either path cannot be canonicalized, the file is outside
/// `base`, or the file cannot be read.
pub fn read_file_within(base: &Path, path: &Path) -> Result<String> {
    let base = base.canonicalize()?;
    let path = path.canonicalize()?;
    if !path.starts_with(&base) {
        return Err(anyhow!(
            "Path escapes its base directory: {}",
            path.display()
        ));
    }
    Ok(fs::read_to_string(path)?)
}

/// Whether `path` is a regular file that can be executed: on Unix, one with
/// an execute bit set. Packages also ship files named after their commands
/// that are not programs, such as the bash completion
/// `share/bash-completion/completions/starship`.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Sets the permission bits of `path` on Unix. Other systems have none, and
/// nothing changes there.
///
/// # Errors
///
/// Returns an error if they cannot be changed.
pub fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Whether a shim must not be put at `link_path`: a file is already there
/// that is not a shim, such as the program itself, which system packages
/// install straight into the bin directory (`/usr/bin`). Creating the shim
/// would delete it. A directory is not such a file; trying to replace one
/// fails as before.
#[must_use]
pub fn shim_would_replace_a_file(link_path: &Path) -> bool {
    fs::symlink_metadata(link_path).is_ok_and(|meta| !meta.is_dir())
        && !is_zoi_shim(link_path)
}

/// Whether `path` is a shim: a symbolic link to a Zoi executable (`zoi`,
/// `zoi-mini`, ...), as [`symlink_file`] creates for a package's `bins`. On
/// Windows, where that needs a privilege, also a copy of this executable or
/// of another version of it.
#[must_use]
pub fn is_zoi_shim(path: &Path) -> bool {
    if cfg!(windows)
        && (is_this_program(path).unwrap_or(false) || is_shim_copy(path))
    {
        return true;
    }
    fs::read_link(path).is_ok_and(|target| {
        target
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("zoi"))
    })
}

/// Whether the file at `path` has the content of the running program.
///
/// # Errors
///
/// Returns an error if one of them cannot be read.
fn is_this_program(path: &Path) -> std::io::Result<bool> {
    is_same_file(path, &std::env::current_exe()?)
}

/// Whether the files `one` and `other` have the same content.
///
/// # Errors
///
/// Returns an error if one of them cannot be read.
fn is_same_file(one: &Path, other: &Path) -> std::io::Result<bool> {
    if fs::metadata(one)?.len() != fs::metadata(other)?.len() {
        return Ok(false);
    }
    Ok(fs::read(one)? == fs::read(other)?)
}

/// Texts that every `zoi` and `zoi-mini` has in its file, those released
/// before this was looked at too, and no other program.
const IN_EVERY_ZOI: [&str; 2] = ["ZOI_SKIP_LOCK", "on_resolve_shim_version"];

/// Whether the file at `path` is a copy of Zoi, of whatever version, that
/// stands in for a tool. Zoi's own programs under their names are none.
fn is_shim_copy(path: &Path) -> bool {
    let is_own = path.file_name().is_none_or(|name| {
        name.to_string_lossy().to_lowercase().starts_with("zoi")
    });
    if is_own || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    fs::read(path).is_ok_and(|content| {
        IN_EVERY_ZOI.iter().all(|text| {
            content
                .windows(text.len())
                .any(|part| part == text.as_bytes())
        })
    })
}

/// Replaces the shims in `dir` that are copies of another version of Zoi
/// than `program` with new ones, and returns how many. One that cannot be
/// replaced is named in a warning.
pub fn refresh_shim_copies(dir: &Path, program: &Path) -> usize {
    let mut refreshed = 0;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let shim = entry.path();
        if is_same_file(&shim, program).unwrap_or(true) || !is_shim_copy(&shim)
        {
            continue;
        }
        match symlink_file(program, &shim) {
            Ok(()) => refreshed += 1,
            Err(e) => eprintln!(
                "{} Could not replace the old shim {}: {e}",
                "Warning:".yellow(),
                shim.display()
            )
        }
    }
    refreshed
}

/// Brings the shims of this user, and of the system for an administrator, to
/// the Zoi at `program` (see [`refresh_shim_copies`]). Only on Windows are
/// there copies: elsewhere a shim is a link, which leads to the new Zoi.
pub fn refresh_shims(program: &Path) {
    if !cfg!(windows) {
        return;
    }
    let system = is_admin().then(get_system_bin_dir);
    let refreshed: usize = get_user_bin_dir()
        .ok()
        .into_iter()
        .chain(system)
        .map(|dir| refresh_shim_copies(&dir, program))
        .sum();
    if refreshed > 0 {
        println!("Brought {refreshed} shim(s) of tools to this Zoi.");
    }
}

/// Quotes `value` as one word for `PowerShell`, which expands nothing in it.
///
/// It also takes the typographic single quotes for the end of the word; each
/// kind stands for itself when it is doubled.
#[must_use]
pub fn powershell_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for c in value.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

/// Creates a symbolic link for a file, handling platform-specific requirements.
///
/// # Errors
///
/// Returns an error if the symlink operation fails.
pub fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    if link.exists() || link.is_symlink() {
        remove_link(link)?;
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_file(target, link).is_err()
            && fs::hard_link(target, link).is_err()
        {
            fs::copy(target, link)?;
        }
        Ok(())
    }
}

/// Whether the current process has administrative privileges: root on Unix,
/// an elevated member of the Administrators group on Windows.
#[must_use]
pub fn is_admin() -> bool {
    #[cfg(unix)]
    {
        nix::unistd::getuid().is_root()
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::{
            CheckTokenMembership, CreateWellKnownSid, SECURITY_MAX_SID_SIZE,
            WinBuiltinAdministratorsSid
        };

        // `u32`s, for the alignment a SID needs.
        let mut sid = [0_u32; SECURITY_MAX_SID_SIZE as usize / 4];
        let mut size = SECURITY_MAX_SID_SIZE;
        let mut member = 0;
        // SAFETY: `sid` has room for the `size` bytes the first call may
        // write, and the second reads the SID it made there. Without a
        // token, that of this process is checked.
        unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                std::ptr::null_mut(),
                sid.as_mut_ptr().cast(),
                &raw mut size
            ) != 0
                && CheckTokenMembership(
                    std::ptr::null_mut(),
                    sid.as_mut_ptr().cast(),
                    &raw mut member
                ) != 0
                && member != 0
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// The file system a path is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSystem {
    /// The same for all paths on it, and for no path on another one.
    pub id: String,
    /// Whether it can share its free space with others that have another
    /// `id` (ZFS datasets, APFS volumes), which nothing here tells.
    pub pooled: bool
}

/// Which file system `path` is on. The subvolumes of a btrfs file system are
/// one, although each has a device number of its own.
///
/// # Errors
///
/// Returns an error if the system cannot tell, for example because `path`
/// does not exist.
pub fn file_system(path: &Path) -> std::io::Result<FileSystem> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        let device = fs::metadata(path)?.dev();
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let pooled = {
            use nix::sys::statfs;

            /// The type of ZFS, which is not part of the kernel.
            const ZFS: statfs::FsType = statfs::FsType(0x2fc1_2fc1);

            let kind = statfs::statfs(path)?.filesystem_type();
            if kind == statfs::BTRFS_SUPER_MAGIC {
                // The upper half of the ID differs between subvolumes: it
                // has the subvolume's number mixed in. The lower half is of
                // the file system's UUID.
                let id = nix::sys::statvfs::statvfs(path)?.filesystem_id();
                return Ok(FileSystem {
                    id: format!("btrfs {:08x}", id & 0xffff_ffff),
                    pooled: false
                });
            }
            kind == ZFS
        };
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let pooled = cfg!(target_os = "macos");
        Ok(FileSystem {
            id: device.to_string(),
            pooled
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;

        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

        let wide: Vec<u16> = fs::canonicalize(path)?
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect();
        // Where the volume is mounted: no longer than the path itself.
        let mut root = vec![0; wide.len() + 1];
        let size = u32::try_from(root.len()).unwrap_or(u32::MAX);
        // SAFETY: `wide` ends with a zero, and `root` has room for `size`
        // characters.
        let done = unsafe {
            GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), size)
        };
        if done == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let root = String::from_utf16_lossy(&root);
        Ok(FileSystem {
            id: root.trim_end_matches('\0').to_lowercase(),
            pooled: false
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The bytes the current user can still write to the filesystem `path` is
/// on.
///
/// # Errors
///
/// Returns an error if the system cannot tell, for example because `path`
/// does not exist.
pub fn available_space(path: &Path) -> std::io::Result<u64> {
    #[cfg(unix)]
    {
        let stat = nix::sys::statvfs::statvfs(path)?;
        // The types differ between the systems.
        #[allow(clippy::useless_conversion)]
        let (blocks, size) = (
            u64::from(stat.blocks_available()),
            u64::from(stat.fragment_size())
        );
        Ok(blocks.saturating_mul(size))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;

        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let wide: Vec<u16> =
            path.as_os_str().encode_wide().chain([0]).collect();
        let mut available = 0;
        // SAFETY: `wide` ends with a zero, and `available` is where the
        // answer goes; the other two answers are not asked for.
        let done = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &raw mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut()
            )
        };
        if done == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(available)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Tells running programs that the environment variables in the registry
/// changed, so that what they start from now on (a new terminal from the
/// Explorer) gets them. It is only a notice: failures are ignored.
#[cfg(windows)]
pub fn broadcast_environment_change() {
    use windows_sys::Win32::Foundation::LPARAM;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE
    };

    /// How long each window may take to answer, in milliseconds.
    const TIMEOUT_MS: u32 = 1000;

    let area: Vec<u16> = "Environment".encode_utf16().chain([0]).collect();
    // SAFETY: `area` ends with a zero and lives until the call returns,
    // which is after every window answered or was given up on. The answer is
    // not asked for, so its pointer may be null.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            area.as_ptr() as LPARAM,
            SMTO_ABORTIFHUNG,
            TIMEOUT_MS,
            std::ptr::null_mut()
        );
    }
}

/// `word` as a POSIX shell reads it back: quoted when it needs it, for
/// showing commands to people.
#[must_use]
pub fn shell_quote(word: &str) -> String {
    // `shlex` quotes more than people are used to (`--root=/mnt`). What a
    // word starts with matters too: `#` is a comment, and zsh expands `=`.
    let plain = !word.is_empty()
        && !word.starts_with(['#', '='])
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@+=,%#".contains(c));
    if plain {
        return word.to_string();
    }
    shlex::Quoter::new()
        .allow_nul(true)
        .quote(word)
        .map_or_else(|_| word.to_string(), std::borrow::Cow::into_owned)
}

/// Whether changing a package in `scope` needs root through `sudo` or `doas`:
/// system scope, not already root, and a target this user cannot write. The
/// target is the sysroot when one is set, otherwise `/`. A `--pure` build's
/// sysroot is a temporary directory the user owns, so installing into it
/// needs no root; escalating there installed into the real system instead,
/// as the root helper did not know the sysroot.
#[must_use]
pub fn system_scope_needs_escalation(scope: crate::types::Scope) -> bool {
    if scope != crate::types::Scope::System || is_admin() {
        return false;
    }
    crate::sysroot::get_sysroot()
        .is_none_or(|root| tempfile::tempfile_in(root).is_err())
}

/// Checks whether the current process runs with an effective UID of 0.
///
/// Unlike [`is_admin`], which inspects the real UID, this reflects the
/// privileges the process actually acts with (e.g. under `sudo`, `doas`, or a
/// setuid wrapper). Always `false` on non-Unix platforms.
pub fn is_effective_root() -> bool {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().is_root()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Whether the user this process acts as owns the file `metadata` is about.
/// Always `true` on non-Unix platforms.
#[must_use]
pub fn is_own_file(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        metadata.uid() == nix::unistd::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

/// Whether a directory below `root` on the way to `path`, or `path` itself,
/// is a link. In a project such a link may have come with the checkout, and
/// lead anywhere.
#[must_use]
pub fn has_link_below(root: &Path, path: &Path) -> bool {
    path.ancestors()
        .take_while(|dir| *dir != root)
        .any(Path::is_symlink)
}

/// Checks that a path is safe to trust when running as root.
///
/// The path (following symlinks) must be owned by UID 0 and must not be
/// writable by its group or by other users. Missing paths and paths whose
/// metadata cannot be read are treated as untrusted. On non-Unix platforms
/// this always returns `true` because the Unix ownership model does not apply.
pub fn is_root_owned_and_protected(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match fs::metadata(path) {
            Ok(meta) => meta.uid() == 0 && meta.mode() & 0o022 == 0,
            Err(_) => false
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

/// The maximum accepted length of a registry handle.
pub const MAX_REGISTRY_HANDLE_LEN: usize = 128;

/// What no registry handle may contain: next to the registries' directories
/// a sync makes others with it in their name (`<handle>.zoi-old`), and it
/// deletes those that an earlier one left.
pub const RESERVED_IN_HANDLES: &str = ".zoi-";

/// Validates a registry handle before it is used as a filesystem path
/// component.
///
/// Registry handles come from remote `repo.yaml` documents and project files,
/// and are joined onto database directories, so they must be a single, plain
/// path component: only ASCII letters, digits, `.`, `_` and `-`, not `.` or
/// `..`, and at most [`MAX_REGISTRY_HANDLE_LEN`] characters. They may not
/// contain [`RESERVED_IN_HANDLES`].
///
/// # Errors
///
/// Returns an error describing why the handle was rejected.
pub fn validate_registry_handle(handle: &str) -> Result<()> {
    if handle.is_empty() {
        return Err(anyhow!("Invalid registry handle: the handle is empty."));
    }
    if handle.len() > MAX_REGISTRY_HANDLE_LEN {
        return Err(anyhow!(
            "Invalid registry handle '{}…': longer than {} characters.",
            handle.chars().take(32).collect::<String>(),
            MAX_REGISTRY_HANDLE_LEN
        ));
    }
    if handle == "." || handle == ".." {
        return Err(anyhow!(
            "Invalid registry handle '{handle}': '.' and '..' are not allowed."
        ));
    }
    if !handle
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(anyhow!(
            "Invalid registry handle '{}': only ASCII letters, digits, '.', \
             '_' and '-' are allowed.",
            handle.escape_debug()
        ));
    }
    if handle.to_ascii_lowercase().contains(RESERVED_IN_HANDLES) {
        return Err(anyhow!(
            "Invalid registry handle '{handle}': '{RESERVED_IN_HANDLES}' is \
             what Zoi names its own files with while it syncs."
        ));
    }
    Ok(())
}

/// Executes a shell command, one of another package manager, and returns an
/// error if it fails. It goes on when the terminal is closed.
///
/// # Errors
///
/// Returns an error if the command fails to execute or returns a non-zero exit
/// status.
pub fn run_shell_command(command_str: &str) -> anyhow::Result<()> {
    let status = if cfg!(target_os = "windows") {
        crate::screen::status(
            Command::new("pwsh").arg("-Command").arg(command_str)
        )?
    } else {
        crate::screen::status(crate::process::outlive_hangup(
            Command::new("bash").arg("-c").arg(command_str)
        ))?
    };
    if !status.success() {
        return Err(anyhow!("Command failed: {command_str}"));
    }
    Ok(())
}

/// Executes a shell command quietly (suppressing output) and returns an error
/// if it fails.
///
/// # Errors
///
/// Returns an error if the command fails to execute or returns a non-zero exit
/// status.
pub fn run_shell_command_quietly(command_str: &str) -> anyhow::Result<()> {
    let status = if cfg!(target_os = "windows") {
        Command::new("pwsh")
            .arg("-Command")
            .arg(command_str)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?
    } else {
        Command::new("bash")
            .arg("-c")
            .arg(command_str)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?
    };
    if !status.success() {
        return Err(anyhow!("Command failed: {command_str}"));
    }
    Ok(())
}

/// Returns true if Zoi is running in "Mini" mode (lightweight, zero-sync).
pub fn is_mini_mode() -> bool {
    std::env::var("ZOI_MINI_MODE").is_ok_and(|v| v == "1")
}

/// Whether somebody can answer a question of [`ask_for_confirmation`].
#[must_use]
pub fn can_ask() -> bool {
    std::env::var("ZOI_TEST").is_err() && stdin().is_tty()
}

/// Prompts the user for confirmation (y/N) unless the `yes` flag is set.
pub fn ask_for_confirmation(prompt: &str, yes: bool) -> bool {
    if yes {
        return true;
    }
    if !can_ask() {
        return false;
    }
    crate::screen::suspend(|| {
        print!("{prompt} [y/N]: ");
        let _ = stdout().flush();
        let mut input = String::new();
        // Ctrl+C is a no.
        if !crate::process::wait_for_answer()
            || stdin().read_line(&mut input).is_err()
        {
            return false;
        }
        is_yes(&input)
    })
}

/// Whether what the user typed at a `[y/N]` question means yes.
#[must_use]
pub fn is_yes(input: &str) -> bool {
    let input = input.trim();
    input.eq_ignore_ascii_case("y") || input.eq_ignore_ascii_case("yes")
}

/// Recursively sets a directory and its contents to be read-only.
///
/// # Errors
///
/// Returns an error if the permission change fails.
pub fn set_path_read_only(path: &Path) -> anyhow::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(path) {
        let entry = entry?;
        let mut perms = fs::metadata(entry.path())?.permissions();
        if !perms.readonly() {
            perms.set_readonly(true);
            fs::set_permissions(entry.path(), perms)?;
        }
    }
    Ok(())
}

/// Recursively ensures a directory and its contents are writable.
///
/// # Errors
///
/// Returns an error if the permission change fails.
pub fn set_path_writable(path: &Path) -> anyhow::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(path) {
        let entry = entry?;
        let mut perms = fs::metadata(entry.path())?.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = perms.mode();
                perms.set_mode(mode | 0o200);
            }
            // World-writable on Unix, which this is not.
            #[cfg(not(unix))]
            #[allow(clippy::permissions_set_readonly_false)]
            {
                perms.set_readonly(false);
            }
            fs::set_permissions(entry.path(), perms)?;
        }
    }
    Ok(())
}

/// Sets the owner and group for a file or directory (Unix only). Their names
/// are those of the system that is installed into (see [`crate::accounts`]).
///
/// # Errors
///
/// Returns an error if the owner or group lookup fails, or if the chown
/// operation fails.
#[cfg(unix)]
pub fn set_path_owner(
    path: &Path,
    owner: &str,
    group: &str
) -> anyhow::Result<()> {
    use nix::unistd::{Gid, Uid, chown};
    let uid = (!owner.is_empty())
        .then(|| crate::accounts::user_id(owner))
        .transpose()?
        .map(Uid::from_raw);
    let gid = (!group.is_empty())
        .then(|| crate::accounts::group_id(group))
        .transpose()?
        .map(Gid::from_raw);
    chown(path, uid, gid)
        .map_err(|e| anyhow!("Failed to chown '{}': {}", path.display(), e))?;
    Ok(())
}

/// Checks if a target platform is compatible with a list of allowed platforms.
pub fn is_platform_compatible(
    current_platform: &str,
    allowed_platforms: &[String]
) -> bool {
    let os_part = current_platform
        .split('-')
        .next()
        .unwrap_or(current_platform);
    let os = match os_part {
        "darwin" => "macos",
        other => other
    };
    allowed_platforms.iter().any(|p| {
        if let Some(rest) = p.strip_prefix("ci:") {
            let target = rest.split(':').next().unwrap_or_default();
            target == current_platform || target == os
        } else {
            let p_norm = if p == "darwin" { "macos" } else { p };
            p_norm == "all" || p_norm == os || p_norm == current_platform
        }
    })
}

/// Validates a package license against SPDX and organizational policies.
pub fn check_license(license: &str) {
    if license.is_empty() || license.eq_ignore_ascii_case("None") {
        return;
    }
    if license.eq_ignore_ascii_case("Proprietary")
        || license.eq_ignore_ascii_case("Unknown")
    {
        return;
    }
    if is_external_license_link(license) {
        println!(
            "{} The license is available at: {}",
            "Warning:".yellow(),
            license.cyan().bold()
        );
        return;
    }
    match spdx::Expression::parse(license) {
        Ok(expr) => {
            if !expr.evaluate(|req| match req.license {
                spdx::LicenseItem::Spdx { id, .. } => id.is_osi_approved(),
                spdx::LicenseItem::Other { .. } => false
            }) {
                println!(
                    "{} License '{}' is not an OSI approved license.",
                    "Warning:".yellow(),
                    license.yellow().bold()
                );
            }
        }
        Err(_) => {
            println!(
                "{} Could not parse license expression '{}'. It may not be a \
                 valid SPDX identifier.",
                "Warning:".yellow(),
                license.yellow().bold()
            );
        }
    }
}

/// Returns `true` if the license value is an external link (a URL) pointing to
/// the license text hosted elsewhere instead of an SPDX identifier.
fn is_external_license_link(license: &str) -> bool {
    let trimmed = license.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

/// Prompts the user to confirm installation from an untrusted (non-official)
/// source.
///
/// # Errors
///
/// Returns an error if the user aborts the operation.
pub fn confirm_untrusted_source(
    source_type: &crate::types::SourceType,
    yes: bool
) -> anyhow::Result<()> {
    if is_mini_mode() {
        return Ok(());
    }
    if source_type == &crate::types::SourceType::OfficialRepo {
        return Ok(());
    }
    let warning_message = match source_type {
        crate::types::SourceType::UntrustedRepo(repo) => {
            format!(
                "The package from repository '@{repo}' is not an official Zoi \
                 repository."
            )
        }
        crate::types::SourceType::LocalFile => {
            "You are installing from a local file.".to_string()
        }
        crate::types::SourceType::Url => {
            "You are installing from a remote URL. This script will be \
             executed with your user's permissions, which could lead to remote \
             code execution if the source is malicious."
                .to_string()
        }
        crate::types::SourceType::GitRepo(repo) => format!(
            "You are installing from an external git repository '{repo}'. \
             This script will be executed with your user's permissions."
        ),
        crate::types::SourceType::OfficialRepo => return Ok(())
    };
    println!(
        "\n{}: {}",
        "SECURITY WARNING".yellow().bold(),
        warning_message
    );
    if ask_for_confirmation(
        "This source is not trusted. Are you sure you want to continue?",
        yes
    ) {
        Ok(())
    } else {
        Err(anyhow!("Operation aborted by user."))
    }
}

/// Directory, inside a package's version directory, holding the pristine
/// copies of its `backup` files that upgrades use for three-way merges.
pub const BACKUP_ORIGINALS_DIR: &str = ".zoiorig";

/// Where the pristine copy of backup file `file` (an absolute path, or a
/// path inside `version_dir`) is kept: under `version_dir/.zoiorig/`,
/// mirroring the file's path relative to the system root (`root/etc/...`) or
/// to the version directory (`store/...`). Configuration directories such as
/// `/etc` then hold only the configuration, and the copies go away with the
/// package.
#[must_use]
pub fn backup_original_path(version_dir: &Path, file: &Path) -> PathBuf {
    let rel = if let Ok(inside) = file.strip_prefix(version_dir) {
        Path::new("store").join(inside)
    } else {
        let root =
            crate::sysroot::get_sysroot().unwrap_or_else(|| PathBuf::from("/"));
        let in_root = file.strip_prefix(&root).unwrap_or(file);
        Path::new("root").join(in_root.strip_prefix("/").unwrap_or(in_root))
    };
    version_dir.join(BACKUP_ORIGINALS_DIR).join(rel)
}

/// Where a package's new version of a configuration file goes when the file
/// on disk was changed and is kept: next to it, `passwd.zoinew`,
/// `resolv.conf.zoinew`.
#[must_use]
pub fn zoinew_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".zoinew");
    file.with_file_name(name)
}

/// Returns where `path` really lands: its directory with every symlink
/// resolved (as far as it exists), plus its own file name.
///
/// Only the directory is resolved. The entry itself may legitimately be a
/// symlink, and resolving it would make `libfoo.so -> libfoo.so.1` look like
/// the same path as `libfoo.so.1`.
#[must_use]
pub fn real_location(path: &Path) -> PathBuf {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    let mut existing = parent;
    let mut missing = Vec::new();
    loop {
        if let Ok(resolved) = fs::canonicalize(existing) {
            let mut out = resolved;
            for part in missing.iter().rev() {
                out.push(part);
            }
            out.push(name);
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(up), Some(part)) => {
                missing.push(part.to_os_string());
                existing = up;
            }
            _ => return path.to_path_buf()
        }
    }
}

/// Where many files really are: each directory is looked for once.
#[derive(Debug, Default)]
pub struct RealLocations(HashMap<PathBuf, PathBuf>);

impl RealLocations {
    /// [`real_location`] of `path`, as it was when a file of the same
    /// directory was asked for first.
    pub fn of(&mut self, path: &Path) -> PathBuf {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return path.to_path_buf();
        };
        if let Some(real) = self.0.get(dir) {
            return real.join(name);
        }
        let real = real_location(path);
        if let Some(found) = real.parent() {
            self.0.insert(dir.to_path_buf(), found.to_path_buf());
        }
        real
    }
}

/// Expands standard Zoi path placeholders (e.g. `${pkgstore}`, `${usrhome}`)
/// in a string.
///
/// Note that `${createpkgdir}` is deliberately not expanded here: it depends
/// on the directory Zoi was invoked from during installation, so resolving it
/// at cleanup time could target an unrelated path. Pooled installations
/// record the absolute location for these entries instead.
///
/// # Errors
///
/// Returns an error if the current directory cannot be determined.
pub fn expand_placeholders(
    path: &str,
    version_dir: &Path,
    scope: crate::types::Scope
) -> Result<String> {
    let placeholders =
        ["${pkgstore}", "${usrroot}", "${usrhome}", "${applications}"];
    for placeholder in placeholders {
        if let Some(index) = path.find(placeholder) {
            if index != 0 || path[placeholder.len()..].contains("${") {
                return Err(anyhow!("Invalid placeholder path: {path}"));
            }
            let suffix =
                path[placeholder.len()..].trim_start_matches(['/', '\\']);
            if Path::new(suffix).components().any(|component| {
                matches!(component, std::path::Component::ParentDir)
            }) {
                return Err(anyhow!(
                    "Placeholder path escapes its root: {path}"
                ));
            }
        }
    }
    if Path::new(path)
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(anyhow!("Path contains parent components: {path}"));
    }

    let mut expanded = path.to_string();
    expanded = expanded.replace("${pkgstore}", &version_dir.to_string_lossy());
    // Recorded paths go on with "/usr/...": without its trailing separator
    // the root ("/", or a sysroot) does not double it ("//usr/...").
    let root = crate::sysroot::apply_sysroot(PathBuf::from("/"))
        .to_string_lossy()
        .into_owned();
    expanded =
        expanded.replace("${usrroot}", root.trim_end_matches(['/', '\\']));
    if expanded.is_empty() {
        expanded = root;
    }
    // The home directory in the target root, as install writes it.
    if let Some(home_dir) = get_target_user_home() {
        expanded = expanded.replace("${usrhome}", &home_dir.to_string_lossy());
    }

    let applications_dir = match scope {
        crate::types::Scope::System => PathBuf::from("/Applications"),
        crate::types::Scope::User => get_target_user_home().map_or_else(
            || PathBuf::from("/Applications"),
            |h| h.join("Applications")
        ),
        crate::types::Scope::Project => std::env::current_dir()
            .unwrap_or_default()
            .join("Applications")
    };
    expanded = expanded
        .replace("${applications}", &applications_dir.to_string_lossy());

    Ok(expanded)
}

/// Strips Zoi staging placeholders to sysroot-relative form for matching.
///
/// Install manifests record system files with placeholders (e.g.
/// `${usrroot}/usr/share/fonts/foo.ttf`), while hook triggers, file
/// databases, and other matchers work with sysroot-relative paths (e.g.
/// `usr/share/fonts/foo.ttf`). This is the canonical stripping logic shared
/// by all crates, it mirrors the placeholder roots used by
/// [`expand_placeholders`], `expand_pooled_path` in `zoi-install`, and the
/// staging-directory mapping in `zoi-package`, but stays scope- and
/// version-independent so it can be used transaction-wide:
///
/// - `${usrroot}/...` -> `...` (matches `apply_sysroot("/")` expansion,
///   relativized).
/// - `${usrhome}/...` -> `...` (stable across machines, unlike expanding to the
///   current home directory).
/// - `${pkgstore}/...` -> `pkgstore/...` (namespaced so store-internal files
///   never match system triggers).
/// - `${applications}/...` -> `...`.
/// - Bare staging forms (`usrroot/...`, `usrhome/...`, `pkgstore/...`) are
///   handled the same way for robustness.
/// - Everything else (including already-absolute `${createpkgdir}` records) is
///   returned unchanged.
#[must_use]
pub fn strip_staging_placeholder(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("${usrroot}/") {
        return rest.to_string();
    }
    if let Some(rest) = path.strip_prefix("${usrroot}") {
        return rest.trim_start_matches('/').to_string();
    }
    if let Some(rest) = path.strip_prefix("${usrhome}/") {
        return rest.to_string();
    }
    if let Some(rest) = path.strip_prefix("${usrhome}") {
        return rest.trim_start_matches('/').to_string();
    }
    if let Some(rest) = path.strip_prefix("${pkgstore}/") {
        return format!("pkgstore/{rest}");
    }
    if let Some(rest) = path.strip_prefix("${pkgstore}") {
        return format!("pkgstore/{}", rest.trim_start_matches('/'));
    }
    if let Some(rest) = path.strip_prefix("${applications}/") {
        return rest.to_string();
    }
    if let Some(rest) = path.strip_prefix("${applications}") {
        return rest.trim_start_matches('/').to_string();
    }
    if let Some(rest) = path.strip_prefix("usrroot/") {
        return rest.to_string();
    }
    if let Some(rest) = path.strip_prefix("usrhome/") {
        return rest.to_string();
    }
    path.to_string()
}

/// Expands only the location-roots (`${usrroot}`, `${usrhome}`) using the
/// same locations as [`expand_placeholders`].
///
/// Unlike [`expand_placeholders`], this needs neither a version directory
/// nor a scope, so it can be used transaction-wide when matching hook
/// triggers against installed files. `${pkgstore}`, `${applications}`,
/// `${createpkgdir}`, and `${pkgluadir}` are left untouched: the store needs
/// a per-package version directory to resolve, and the others are
/// scope-dependent.
#[must_use]
pub fn expand_staging_root_placeholders(path: &str) -> String {
    let mut expanded = path.to_string();
    expanded = expanded.replace(
        "${usrroot}",
        &crate::sysroot::apply_sysroot(PathBuf::from("/")).to_string_lossy()
    );
    if let Some(home_dir) = get_user_home() {
        expanded = expanded.replace("${usrhome}", &home_dir.to_string_lossy());
    }
    expanded
}

/// Expands the `~` character to the user's home directory.
pub fn expand_tilde<P: AsRef<Path>>(path: P) -> PathBuf {
    let path = path.as_ref();
    if !path.starts_with("~") {
        return path.to_path_buf();
    }
    if let Some(home_dir) = get_user_home() {
        if path == Path::new("~") {
            return home_dir;
        }
        if let Ok(stripped) = path.strip_prefix("~/") {
            return home_dir.join(stripped);
        }
    }
    path.to_path_buf()
}

/// Detects and returns the current shell being used.
pub fn get_current_shell() -> Option<Shell> {
    if cfg!(windows) {
        return Some(Shell::PowerShell);
    }
    if let Ok(shell_path) = std::env::var("SHELL") {
        let shell_name = Path::new(&shell_path).file_name()?.to_str()?;
        match shell_name {
            "bash" => Some(Shell::Bash),
            "zsh" => Some(Shell::Zsh),
            "fish" => Some(Shell::Fish),
            "elvish" => Some(Shell::Elvish),
            "pwsh" => Some(Shell::PowerShell),
            _ => None
        }
    } else {
        None
    }
}

/// The shell program names Zoi is willing to execute on the user's behalf.
///
/// `SHELL` is an environment variable, so it is attacker-influenced whenever
/// Zoi runs inside an environment it does not control: a CI job with a polluted
/// environment, a package post-install hook, or a container entrypoint. Passing
/// that value straight to `Command::new` turns the variable into an arbitrary
/// program-execution primitive, which is exactly what the command-injection
/// scanners flag. Restricting the executable to a known set of shells means the
/// worst an attacker achieves is picking *which* shell runs, not *what* runs.
const TRUSTED_SHELLS: &[&str] = &[
    "bash",
    "sh",
    "dash",
    "zsh",
    "fish",
    "elvish",
    "ksh",
    "mksh",
    "ash",
    "pwsh",
    "powershell",
    "nu"
];

/// Resolves the shell binary to launch for interactive sessions.
///
/// The value of `SHELL` is used when it names one of [`TRUSTED_SHELLS`],
/// otherwise the platform default is returned. Only the *file name* is
/// inspected: an absolute path such as `/bin/zsh` is fine, but
/// `/tmp/evil/payload` is not a shell and must never be executed.
///
/// # Errors
///
/// This function currently cannot fail; the `Result` is kept so callers can
/// treat shell resolution as fallible if the trusted set ever needs to load
/// from configuration.
pub fn resolve_shell_binary() -> Result<String> {
    Ok(trusted_shell_name(std::env::var("SHELL").ok().as_deref()))
}

/// The pure half of [`resolve_shell_binary`], split out so it can be tested
/// without mutating the process-wide `SHELL` variable (which would race with
/// every other test in the binary).
fn trusted_shell_name(shell_path: Option<&str>) -> String {
    let default = if cfg!(windows) { "pwsh" } else { "bash" };

    let Some(shell_path) = shell_path else {
        return default.to_string();
    };

    // `file_name` rather than the raw value, so `/bin/bash` matches while
    // `bash; rm -rf /` does not.
    let file_name = Path::new(shell_path).file_name().and_then(|n| n.to_str());

    match file_name {
        Some(name) if TRUSTED_SHELLS.contains(&name) => name.to_string(),
        // `SHELL` is unset, empty, or names something we do not trust. Falling
        // back to the default is the safe outcome: the user still gets a
        // shell, just not the one they may have been tricked into asking for.
        _ => default.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stamp in whole seconds is from a filesystem with nothing finer.
    #[test]
    fn stamps_settle_by_what_the_filesystem_stores() {
        let read_at = std::time::UNIX_EPOCH + Duration::from_secs(100);
        let settled = |modified_ns| {
            FileStamp {
                len: 1,
                modified_ns,
                dev: 0,
                ino: 1
            }
            .settled_before(read_at)
        };
        assert!(settled(99_500_000_000));
        assert!(!settled(99_950_000_000));
        assert!(!settled(99_000_000_000));
        assert!(settled(98_000_000_000));
    }

    /// Whoever looks at a package while it is updated finds one version of it
    /// or the other.
    #[cfg(unix)]
    #[test]
    fn a_package_has_a_latest_version_at_any_time() {
        let package = tempfile::tempdir().expect("package directory");
        for version in ["1.0-1", "1.0-2"] {
            let dir = package.path().join(version);
            fs::create_dir(&dir).expect("version directory");
            fs::write(dir.join("manifest.json"), version).expect("manifest");
        }
        // A directory in its place, as an early Zoi made it, is replaced too.
        let latest = package.path().join("latest");
        fs::create_dir(&latest).expect("directory");
        link_latest(package.path(), "1.0-1").expect("link");
        let manifest = latest.join("manifest.json");
        std::thread::scope(|scope| {
            let updates = scope.spawn(|| {
                for _ in 0..2000 {
                    for version in ["1.0-2", "1.0-1"] {
                        link_latest(package.path(), version).expect("link");
                    }
                }
            });
            while !updates.is_finished() {
                let read = fs::read_to_string(&manifest);
                // macOS says this when a link is replaced while it is
                // followed. It is not the same as nothing being there.
                if cfg!(target_os = "macos")
                    && read.as_ref().is_err_and(|e| {
                        e.kind() == std::io::ErrorKind::InvalidInput
                    })
                {
                    continue;
                }
                assert!(read.is_ok(), "{read:?}");
            }
        });
        assert_eq!(fs::read_link(&latest).ok(), Some("1.0-1".into()));
        assert_eq!(fs::read_dir(package.path()).expect("read").count(), 3);
    }

    /// `PowerShell` ends a quoted word at each of its single quotes.
    #[test]
    fn powershell_words_end_at_no_quote_in_them() {
        for quote in ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'] {
            assert_eq!(
                powershell_quote(&format!("a{quote}$b")),
                format!("'a{quote}{quote}$b'")
            );
        }
        assert_eq!(powershell_quote("\u{201c}"), "'\u{201c}'");
    }

    #[test]
    fn os_release_values_are_unquoted_as_the_shell_does() {
        let fields = parse_os_release(
            "# comment\nNAME=\"Parlex \
             Linux\"\nID='parlex'\nVERSION_ID=1.0\nPRETTY_NAME=\"A \\\"B\\\" \
             \\$5\"\nEMPTY=\n"
        );
        let field = |key: &str| fields.get(key).map(String::as_str);
        assert_eq!(field("NAME"), Some("Parlex Linux"));
        assert_eq!(field("ID"), Some("parlex"));
        assert_eq!(field("VERSION_ID"), Some("1.0"));
        assert_eq!(field("PRETTY_NAME"), Some("A \"B\" $5"));
        assert_eq!(field("EMPTY"), Some(""));
        assert_eq!(fields.len(), 5);
    }

    #[test]
    fn words_are_quoted_when_a_shell_needs_it() {
        for plain in ["--root=/mnt", "@core/foo@1.2-3", "a,b%c", "x#dev"] {
            assert_eq!(shell_quote(plain), plain);
        }
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("foo@>=2"), "'foo@>=2'");
        assert_eq!(shell_quote("#zoidberg@foo"), "'#zoidberg@foo'");
        for word in ["it's", "$HOME `x` \"!\" ^", "a\\b", "~", "=ls"] {
            assert_eq!(
                shlex::split(&shell_quote(word)),
                Some(vec![word.to_string()])
            );
        }
    }

    #[test]
    fn free_space_is_known_for_a_path_that_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(available_space(dir.path()).expect("space") > 0);
        assert!(available_space(&dir.path().join("missing")).is_err());

        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).expect("directory");
        assert_eq!(
            file_system(dir.path()).expect("file system"),
            file_system(&sub).expect("file system")
        );
        assert!(file_system(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn detects_http_and_https_external_license_links() {
        assert!(is_external_license_link("https://example.com/LICENSE"));
        assert!(is_external_license_link("http://example.com/license"));
        assert!(is_external_license_link("  https://example.com/MIT.txt  "));
    }

    #[test]
    fn accepts_trusted_shell_paths() {
        // An absolute path is fine as long as the final component is a shell.
        assert_eq!(trusted_shell_name(Some("/bin/bash")), "bash");
        assert_eq!(trusted_shell_name(Some("/usr/bin/zsh")), "zsh");
        assert_eq!(trusted_shell_name(Some("/usr/local/bin/fish")), "fish");
        assert_eq!(trusted_shell_name(Some("bash")), "bash");
    }

    #[test]
    fn durations_read_as_people_say_them() {
        use std::time::Duration;

        use super::human_duration;

        assert_eq!(human_duration(Duration::from_secs(42)), "42s");
        assert_eq!(human_duration(Duration::from_secs(364)), "6m 4s");
        assert_eq!(human_duration(Duration::from_mins(62)), "1h 2m");
    }

    #[test]
    fn rejects_untrusted_shell_values() {
        let default = if cfg!(windows) { "pwsh" } else { "bash" };

        // An arbitrary program must never be handed to Command::new.
        assert_eq!(trusted_shell_name(Some("/tmp/evil/payload")), default);
        // Shell metacharacters must not survive as a program name.
        assert_eq!(trusted_shell_name(Some("bash; rm -rf /")), default);
        assert_eq!(trusted_shell_name(Some("$(id)")), default);
        assert_eq!(trusted_shell_name(Some("")), default);
        assert_eq!(trusted_shell_name(Some("/bin/../evil")), default);
        // Unset falls back to the platform default.
        assert_eq!(trusted_shell_name(None), default);
    }

    #[test]
    fn does_not_treat_spdx_or_special_values_as_links() {
        assert!(!is_external_license_link("MIT"));
        assert!(!is_external_license_link("Apache-2.0"));
        assert!(!is_external_license_link("None"));
        assert!(!is_external_license_link("Proprietary"));
        assert!(!is_external_license_link("Unknown"));
    }

    #[test]
    fn url_license_is_flagged_before_spdx_parsing() {
        assert!(is_external_license_link("https://example.com/LICENSE"));
        assert!(
            spdx::Expression::parse("https://example.com/LICENSE").is_err()
        );
    }

    #[test]
    fn staging_placeholder_strips_to_sysroot_relative_form() {
        assert_eq!(
            strip_staging_placeholder("${usrroot}/usr/share/fonts/foo.ttf"),
            "usr/share/fonts/foo.ttf"
        );
        assert_eq!(
            strip_staging_placeholder("${usrhome}/.local/share/fonts/foo.ttf"),
            ".local/share/fonts/foo.ttf"
        );
        assert_eq!(
            strip_staging_placeholder("${pkgstore}/bin/foo"),
            "pkgstore/bin/foo"
        );
        assert_eq!(
            strip_staging_placeholder("${applications}/MyApp.app"),
            "MyApp.app"
        );
        assert_eq!(
            strip_staging_placeholder("/usr/share/fonts/foo.ttf"),
            "/usr/share/fonts/foo.ttf"
        );
    }

    #[test]
    fn staging_root_expansion_uses_canonical_locations() {
        let expanded =
            expand_staging_root_placeholders("${usrroot}/usr/share/fonts");
        assert!(
            expanded.ends_with("/usr/share/fonts"),
            "unexpected expansion: {expanded}"
        );
        // Store placeholder needs a version dir, so it stays untouched.
        assert_eq!(
            expand_staging_root_placeholders("${pkgstore}/bin/foo"),
            "${pkgstore}/bin/foo"
        );
    }
}
