//! Anonymous telemetry for Zoi.
//!
//! This crate handles the collection and transmission of anonymous usage
//! statistics to help improve Zoi. It ensures privacy by only collecting
//! non-identifiable data and requiring explicit user opt-in.
//!
//! Backends:
//! - `PostHog` via a small built-in client ([`posthog`]) for success-only
//!   analytics: per-action install/uninstall package events plus a bare daily
//!   active-user ping (`dau`, no command identity). Delivery is asynchronous:
//!   producers append events to a durable disk queue (`state/telemetry/queue/`,
//!   see [`queue`]) and spawn a detached `zoi telemetry flush` child, so the
//!   CLI hot path never touches the network and slow networks never stall
//!   command exit. Every event carries the anonymous client ID as
//!   `distinct_id`, so DAU/WAU/MAU fall out of any event stream.
//! - Sentry via a small built-in client ([`sentry`]) for error tracking and
//!   release health: panics, explicit `capture_error` calls on command
//!   failures, and one session per invocation.
//! - Local crash reports in `$XDG_STATE_HOME/zoi/crash/*.zoicrash` (Sentry
//!   envelope format), see [`crash`]. These are the reliable crash channel:
//!   they are written synchronously by the panic hook even under `panic =
//!   "abort"`, where in-memory events may never be sent.

#[macro_use]
extern crate zoi_core;

use std::error::Error;
use std::fs;

use serde::Serialize;
use uuid::Timestamp;

pub mod crash;
pub mod posthog;
pub mod queue;
pub mod redact;
pub mod sentry;

/// Represents an anonymous telemetry event sent to `PostHog`.
#[derive(Debug, Serialize)]
pub struct PackageEvent<'a> {
    /// Unique anonymous identifier for the client.
    pub client_id: &'a str,
    /// The name of the event (e.g. "install", "uninstall").
    pub event: &'a str,
    /// RFC3339 formatted timestamp of the event.
    pub ts: String,
    /// Version of the Zoi application.
    pub app_version: &'a str,
    /// Operating system name.
    pub os: &'a str,
    /// CPU architecture.
    pub arch: &'a str,
    /// Linux distribution name, if applicable.
    pub distro: Option<String>,
    /// The user's current shell.
    pub shell: Option<String>,
    /// Minimal package metadata.
    pub package: MinimalPackage<'a>,
    /// Type of the package (e.g. "Package", "App").
    pub package_type: &'a str,
    /// Installation scope (e.g. "global", "user").
    pub scope: String,
    /// Reason for the installation: "direct", "dependency" or "unknown".
    ///
    /// The parent package of a dependency is deliberately not included.
    pub reason: String,
    /// How the package was installed (e.g. "source", "binary").
    pub install_type: Option<String>
}

/// A privacy-preserving subset of package metadata for analytics.
#[derive(Debug, Serialize)]
pub struct MinimalPackage<'a> {
    /// Name of the package.
    pub name: &'a str,
    /// Optional sub-package name.
    pub sub_package: Option<&'a String>,
    /// Repository where the package is hosted.
    pub repo: &'a str,
    /// Package version.
    pub version: &'a str,
    /// License of the package.
    pub license: &'a str,
    /// Maintainer of the package.
    pub maintainer: MinimalPerson<'a>,
    /// Original author of the package.
    pub author: Option<MinimalPerson<'a>>,
    /// Registry handle.
    pub registry: &'a str,
    /// Scheme and host of the registry URL, without credentials, port, path,
    /// query or fragment (see [`sanitize_registry_url`]).
    pub registry_url: String
}

/// A minimal representation of a person (maintainer or author) for telemetry.
///
/// Email addresses are deliberately not included.
#[derive(Debug, Serialize)]
pub struct MinimalPerson<'a> {
    /// Name of the person.
    pub name: &'a str,
    /// Optional website URL.
    pub website: Option<&'a String>
}

/// Reduces a registry URL to the part that is safe to report.
///
/// Registry URLs can embed credentials (userinfo before the host), access
/// tokens in the query string, or private paths, none of which belong in
/// analytics. Only `scheme://host` is kept; scp-style git URLs
/// (`git@host:path`) reduce to `ssh://host`. Anything else, such as a local
/// path, is reported as `"local"`, and an empty value as `"unknown"`.
pub fn sanitize_registry_url(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() || url == "unknown" {
        return "unknown".to_string();
    }

    let host_of = |authority: &str| -> String {
        // Drop userinfo (`user:pass@`) and any port.
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = if host.starts_with('[') {
            // IPv6 literal: keep the bracketed address, drop the port.
            host.split_once(']')
                .map_or(host.to_string(), |(addr, _)| format!("{addr}]"))
        } else {
            host.split(':').next().unwrap_or_default().to_string()
        };
        host.to_ascii_lowercase()
    };

    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if scheme == "file" {
            return "local".to_string();
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host = host_of(authority);
        if host.is_empty() {
            return "unknown".to_string();
        }
        return format!("{scheme}://{host}");
    }

    // scp-like syntax: `[user@]host:path`, where the host part contains no
    // slash. Anything else without a scheme is a local path.
    if let Some((authority, _path)) = url.split_once(':')
        && !authority.contains(['/', '\\'])
        // A single letter is a Windows drive (`C:\...`), not a host.
        && authority.len() > 1
    {
        let host = host_of(authority);
        if !host.is_empty() {
            return format!("ssh://{host}");
        }
    }

    "local".to_string()
}

/// Returns the path to the file where the anonymous client ID is stored.
fn get_client_id_path() -> Result<std::path::PathBuf, Box<dyn Error>> {
    Ok(zoi_core::utils::get_user_state_dir()?
        .join("telemetry")
        .join("client_id"))
}

/// Returns the anonymous client ID, or "unknown" if it cannot be retrieved.
pub fn get_anonymous_id() -> String {
    ensure_client_id().unwrap_or_else(|_| "unknown".to_string())
}

/// Ensures that an anonymous client ID exists, creating a new one if necessary.
fn ensure_client_id() -> Result<String, Box<dyn Error>> {
    let path = get_client_id_path()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Anything but a UUID is what a write that was interrupted left behind.
    if let Ok(id) = fs::read_to_string(&path)
        && let Ok(id) = uuid::Uuid::parse_str(id.trim())
    {
        return Ok(id.to_string());
    }
    let id = new_uuid();
    let partial = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&partial, &id)?;
    fs::rename(&partial, &path)?;
    Ok(id)
}

/// A new time-ordered (v7) UUID.
fn new_uuid() -> String {
    let ts = Timestamp::from_unix(
        uuid::NoContext,
        jiff::Timestamp::now().as_millisecond().cast_unsigned(),
        0
    );
    uuid::Uuid::new_v7(ts).to_string()
}

/// Returns `true` when the user has opted-in to telemetry.
pub fn telemetry_enabled() -> bool {
    zoi_core::config::read_config().is_ok_and(|c| c.telemetry_enabled)
}

/// Whether telemetry is off for this user: in their own configuration, or in
/// the system's when theirs says nothing or may not say it.
///
/// Not what [`telemetry_enabled`] says: that is also `false` in the directory
/// of a project that turns it off.
fn is_turned_off() -> anyhow::Result<bool> {
    use zoi_core::config_settings::{Setting, own_value, path};
    let Some(setting) = Setting::find("telemetry_enabled") else {
        return Ok(false);
    };
    let own = if setting.is_locked(&zoi_core::config::read_config()?) {
        None
    } else {
        own_value(&path(false)?, setting)?
    };
    let value = match own.filter(|value| !value.is_null()) {
        Some(value) => Some(value),
        None => own_value(&path(true)?, setting)?
    };
    Ok(value.and_then(|value| value.as_bool()) != Some(true))
}

/// Deletes this user's events that were not sent yet if telemetry is off for
/// them.
///
/// Whoever turns it off for everyone cannot do that for the others, so it is
/// done when each of them runs Zoi (see [`init_telemetry`]).
///
/// # Errors
///
/// Returns an error if the configuration cannot be read (nothing is deleted
/// then) or an event cannot be deleted.
pub fn forget_events_if_off() -> anyhow::Result<()> {
    if !queue::list_queued().is_empty() && is_turned_off()? {
        queue::clear()?;
    }
    Ok(())
}

/// Resolves the `PostHog` project API key.
///
/// Precedence: runtime `POSTHOG_API_KEY` env, then build-time
/// `option_env!("POSTHOG_API_KEY")`. An explicitly-set (even empty) runtime
/// value always wins so tests and users can override a baked-in key with an
/// empty value to mean "no key".
pub fn resolve_posthog_key() -> String {
    if let Ok(v) = std::env::var("POSTHOG_API_KEY") {
        return v;
    }
    option_env!("POSTHOG_API_KEY")
        .unwrap_or_default()
        .to_string()
}

/// Resolves the `PostHog` ingest host.
///
/// Precedence: runtime `POSTHOG_API_HOST` env, then build-time
/// `option_env!("POSTHOG_API_HOST")`, then the EU default.
pub fn resolve_posthog_host() -> String {
    std::env::var("POSTHOG_API_HOST")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| {
            option_env!("POSTHOG_API_HOST")
                .unwrap_or("https://eu.i.posthog.com")
                .to_string()
        })
}

/// Resolves the Sentry DSN.
///
/// Precedence: runtime `SENTRY_DSN` env, then build-time
/// `option_env!("SENTRY_DSN")`. Returns `None` when unset. Like
/// [`resolve_posthog_key`], an explicitly-set (even empty) runtime value
/// wins over a baked-in one.
pub fn resolve_sentry_dsn() -> Option<String> {
    if let Ok(v) = std::env::var("SENTRY_DSN") {
        return if v.trim().is_empty() { None } else { Some(v) };
    }
    option_env!("SENTRY_DSN")
        .map(std::string::ToString::to_string)
        .filter(|v| !v.trim().is_empty())
}

/// `SENTRY_ENVIRONMENT` is a free-form tag attached to every Sentry
/// event/envelope (e.g. `production`, `development`, `ci`).
pub fn resolve_environment() -> String {
    if let Ok(v) = std::env::var("SENTRY_ENVIRONMENT")
        && !v.trim().is_empty()
    {
        return v;
    }
    if let Some(v) = option_env!("SENTRY_ENVIRONMENT")
        && !v.trim().is_empty()
    {
        return v.to_string();
    }
    if std::env::var("GITLAB_CI").is_ok() || std::env::var("CI").is_ok() {
        return "ci".to_string();
    }
    if cfg!(debug_assertions) {
        "development".to_string()
    } else {
        "production".to_string()
    }
}

/// Whether this build of Zoi knows where to send anything: a `PostHog` key or
/// a Sentry DSN was built in or is set in the environment.
#[must_use]
pub fn is_configured() -> bool {
    !resolve_posthog_key().trim().is_empty() || resolve_sentry_dsn().is_some()
}

/// Returns the release string attached to telemetry events.
pub fn app_release() -> String {
    option_env!("ZOI_COMMIT_HASH").map_or_else(
        || format!("zoi@{}", env!("CARGO_PKG_VERSION")),
        |hash| format!("zoi@{}+{}", env!("CARGO_PKG_VERSION"), hash)
    )
}

/// Builds a blocking `PostHog` client for the detached flush worker, or
/// `None` when telemetry must stay silent (opted-out, offline, missing API
/// key, or running as `zoi-mini`, which is never tracked).
///
/// Only the background flusher (`zoi telemetry flush`, see [`queue`]) builds
/// this client: no CLI invocation waits on it, so timeouts are generous to
/// maximize delivery odds on slow networks instead of bounding exit lag.
fn posthog_client() -> Option<posthog::Client> {
    if !telemetry_enabled()
        || zoi_core::offline::is_offline()
        || zoi_core::utils::is_mini_mode()
    {
        return None;
    }
    let key = resolve_posthog_key();
    if key.trim().is_empty() {
        return None;
    }
    let host = resolve_posthog_host();
    // - Generous on purpose: only the detached flusher uses this client and
    //   nothing waits on it, so slow networks get every chance to deliver.
    posthog::Client::new(&key, &host, std::time::Duration::from_secs(10)).ok()
}

/// Initializes Sentry for this process when telemetry is opted-in.
///
/// Returns a guard that must be kept alive for the process lifetime (dropping
/// it flushes queued events). Returns `None` when opted-out, offline, when no
/// DSN is configured, or when running as `zoi-mini`, which is never tracked.
/// `send_default_pii` is always `false` to honor the no-IP privacy guarantee.
///
/// Release health is enabled: each CLI invocation is tracked as one
/// `Application` session linked to the release, so Sentry reports adoption,
/// crash-free users, and crash-free sessions per release. Note the release
/// name is the custom [`app_release`] value (`zoi@<version>+<commit>`, which
/// the `sentry:release` CI job reproduces).
///
/// The exit send is deliberately capped at 500ms: dropping the guard ends
/// the session and sends it with any captured events. Telemetry must never
/// stall the CLI, so on slow networks some session closes are dropped
/// instead of holding the process open. Fast networks deliver well within
/// the budget, so release health stays accurate there. (Truly backgrounding
/// delivery past exit is impossible: process exit kills all threads, so any
/// guaranteed delivery must complete beforehand.)
pub fn init_sentry() -> Option<sentry::Guard> {
    if !telemetry_enabled()
        || zoi_core::offline::is_offline()
        || zoi_core::utils::is_mini_mode()
    {
        return None;
    }
    let dsn = resolve_sentry_dsn().filter(|s| !s.is_empty())?;
    let dsn = sentry::Dsn::parse(&dsn).ok()?;
    Some(sentry::init(
        dsn,
        resolve_environment(),
        app_release(),
        std::time::Duration::from_millis(500)
    ))
}

/// Guards held for the process lifetime by [`init_telemetry`].
pub struct TelemetryGuards {
    /// Sentry guard, present only when opted-in with a DSN.
    pub sentry_guard: Option<sentry::Guard>
}

/// Installs crash handling and initializes opt-in backends.
///
/// Behavior:
/// - Always installs the local panic hook so crashes are saved to
///   `$XDG_STATE_HOME/zoi/crash/*.zoicrash` (no network, no opt-in needed).
/// - Deletes the events that wait to be sent when telemetry was turned off,
///   also by the administrator (see [`forget_events_if_off`]).
/// - Initializes Sentry only when opted-in.
/// - When `prompt_pending` is set, the user is opted-in, and the process runs
///   interactively with pending crash files, asks the user whether to upload
///   them now. Otherwise files stay local and the user is never prompted.
///   Callers should pass `false` for telemetry-management commands (e.g. `zoi
///   telemetry disable`), so opting out is never gated behind an upload prompt
///   for potentially sensitive reports. Each report is asked about once.
///
/// For a command nobody typed, use [`init_crash_reports`].
pub fn init_telemetry(prompt_pending: bool) -> TelemetryGuards {
    crash::install_panic_hook();
    // They are never sent while it is off, so this can wait for a next time.
    let _ = forget_events_if_off();
    let sentry_guard = init_sentry();
    if prompt_pending && telemetry_enabled() && sentry_guard.is_some() {
        prompt_pending_crashes();
    }
    TelemetryGuards { sentry_guard }
}

/// Installs the local crash handling only: nothing is sent or asked.
///
/// For commands that run by themselves (the shell hook at every prompt,
/// completions, the queue flusher). A session for each would delay the
/// prompt and drown the real ones.
pub fn init_crash_reports() -> TelemetryGuards {
    crash::install_panic_hook();
    TelemetryGuards { sentry_guard: None }
}

/// Prompts to upload pending crash reports (opt-in only, TTY only).
fn prompt_pending_crashes() {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return;
    }
    let pending = crash::take_unasked();
    if pending.is_empty() {
        return;
    }
    eprintln!(
        "Found {} unsent crash report(s) in $XDG_STATE_HOME/zoi/crash. You \
         are asked once; 'zoi telemetry crash send' uploads one later.",
        pending.len()
    );
    for path in &pending {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");
        if zoi_core::utils::ask_for_confirmation(
            &format!("Upload crash report {name} to Sentry?"),
            false
        ) {
            match crash::send_crash_report(path) {
                Ok(true) => {
                    eprintln!("Uploaded {name}. Removing local copy.");
                    let _ = fs::remove_file(path);
                }
                Ok(false) => {}
                Err(e) => eprintln!("Failed to upload {name}: {e}")
            }
        }
    }
}

/// Securely captures an anonymous event for delivery to `PostHog`.
///
/// The hot path never touches the network: the event is appended to the
/// durable disk queue and a detached `zoi telemetry flush` child is spawned
/// (see [`queue`]), so slow networks never stall the CLI. `Ok(true)` means
/// accepted for delivery, not delivered; files that fail stay queued and are
/// retried by the next flush.
///
/// Privacy Guarantee:
/// - No IP addresses, hostnames, or personal data are ever collected (every
///   event is sent with `$geoip_disable`).
/// - The `client_id` is a randomly generated UUID v7 stored in the Zoi user
///   state directory under `telemetry/client_id`.
/// - Telemetry is strictly opt-in. This function returns `Ok(false)`
///   immediately if `telemetry_enabled` is not set to `true` in the user's
///   config, and in a build without a `PostHog` API key. Offline commands are
///   queued and delivered once back online.
/// - `zoi-mini` is never tracked: this function returns `Ok(false)` for it even
///   when telemetry is enabled. (`zoid` follows the user's opt-in like the main
///   CLI.)
/// - The detached flusher child itself never enqueues.
///
/// Data collected is limited to exactly:
/// - the anonymous `client_id`, the event name (e.g. install/uninstall) and a
///   timestamp;
/// - the Zoi version and basic environment info: OS, CPU architecture, Linux
///   distribution name and the current shell;
/// - public package metadata: name, sub-package, repo, version, license,
///   package type, and the maintainer's and author's name and website (never
///   their email addresses, and never the package description);
/// - the registry handle and the registry's `scheme://host` only (credentials,
///   port, path, query and fragment are stripped, see
///   [`sanitize_registry_url`]);
/// - the install scope, the install reason (`direct`, `dependency` or
///   `unknown`, without naming the parent package) and the install type.
///
/// # Errors
///
/// Returns an error if:
/// - The Zoi configuration cannot be read.
/// - The anonymous client ID cannot be ensured.
/// - The event cannot be appended to the delivery queue.
pub fn posthog_capture_event(
    event_name: &str,
    pkg: &zoi_core::types::Package,
    app_version: &str,
    registry_handle: &str,
    install_type: Option<&str>
) -> Result<bool, Box<dyn Error>> {
    let config = zoi_core::config::read_config()?;
    if !config.telemetry_enabled {
        return Ok(false);
    }
    // `zoi-mini` (zero-sync helper) is never tracked, even when the user
    // opted-in on the main CLI. (`zoid` follows the user's opt-in.)
    if zoi_core::utils::is_mini_mode() {
        return Ok(false);
    }
    // - The detached flusher child delivers; it must never enqueue itself.
    if queue::is_flusher_child() {
        return Ok(false);
    }

    // A build without a key has nowhere to send it: `zoi telemetry status`
    // says so.
    if resolve_posthog_key().trim().is_empty() {
        return Ok(false);
    }

    let client_id = ensure_client_id()?;

    let platform = zoi_core::utils::get_platform()
        .unwrap_or_else(|_| "unknown-unknown".into());
    let mut parts = platform.split('-');
    let os = parts.next().unwrap_or("unknown");
    let arch = parts.next().unwrap_or("unknown");
    let distro = zoi_core::utils::get_linux_distribution();
    let shell = zoi_core::utils::get_current_shell().map(|s| s.to_string());

    let package_type_str = match pkg.package_type {
        zoi_core::types::PackageType::Package => "Package",
        zoi_core::types::PackageType::Collection => "Collection",
        zoi_core::types::PackageType::App => "App",
        zoi_core::types::PackageType::Extension => "Extension"
    };

    let scope_str = format!("{:?}", pkg.scope).to_lowercase();
    let reason_str = match &pkg.reason {
        Some(zoi_core::types::InstallReason::Direct) => "direct".to_string(),
        Some(zoi_core::types::InstallReason::Dependency { .. }) => {
            "dependency".to_string()
        }
        None => "unknown".to_string()
    };

    let registry_url = config
        .default_registry
        .as_ref()
        .filter(|r| r.handle == registry_handle)
        .map(|r| r.url.as_str())
        .or_else(|| {
            config
                .added_registries
                .iter()
                .find(|r| r.handle == registry_handle)
                .map(|r| r.url.as_str())
        })
        .map_or_else(|| "unknown".to_string(), sanitize_registry_url);

    let ev = PackageEvent {
        client_id: &client_id,
        event: event_name,
        ts: jiff::Timestamp::now().to_string(),
        app_version,
        os,
        arch,
        distro,
        shell,
        package: MinimalPackage {
            name: &pkg.name,
            sub_package: pkg.sub_package.as_ref(),
            repo: &pkg.repo,
            version: pkg.version.as_deref().unwrap_or("unknown"),
            license: &pkg.license,
            maintainer: MinimalPerson {
                name: &pkg.maintainer.name,
                website: pkg.maintainer.website.as_ref()
            },
            author: pkg.author.as_ref().map(|a| MinimalPerson {
                name: &a.name,
                website: a.website.as_ref()
            }),
            registry: registry_handle,
            registry_url
        },
        package_type: package_type_str,
        scope: scope_str,
        reason: reason_str,
        install_type: install_type.map(std::string::ToString::to_string)
    };

    let props = serde_json::to_value(&ev)
        .map_err(|e| format!("Failed to serialize telemetry event: {e}"))?;
    let props_map = props.as_object().cloned().unwrap_or_default();

    // - Local I/O only: the detached flusher delivers after this process exits,
    //   so even a stalled network cannot delay the command.
    queue::enqueue(event_name, client_id.as_str(), &props_map)?;
    queue::spawn_flusher();
    Ok(true)
}

/// Minimum interval between two daily active-user pings.
///
/// One ping per day is enough for DAU/WAU/MAU - this keeps analytics chatter
/// down instead of reporting every CLI invocation.
const DAU_PING_THROTTLE_MS: u128 = 24 * 60 * 60 * 1000;

/// Returns the path of the file recording when the last DAU ping was sent.
fn get_last_dau_ts_path() -> Result<std::path::PathBuf, Box<dyn Error>> {
    Ok(zoi_core::utils::get_user_state_dir()?
        .join("telemetry")
        .join("last_dau_ts"))
}

/// Returns `true` when a DAU ping was sent less than 24 hours ago.
fn dau_ping_throttled(now_ms: u128) -> bool {
    let last = get_last_dau_ts_path()
        .and_then(|p| {
            std::fs::read_to_string(&p)
                .map_err(|e| Box::new(e) as Box<dyn Error>)
        })
        .ok()
        .and_then(|s| s.trim().parse::<u128>().ok());
    is_throttled_since(last, now_ms)
}

/// Pure throttle decision: `true` when `last` marks a send inside the
/// 24-hour window ending at `now_ms`. A missing or unparsable timestamp
/// means "never sent", which is never throttled.
fn is_throttled_since(last: Option<u128>, now_ms: u128) -> bool {
    last.is_some_and(|sent| now_ms.saturating_sub(sent) < DAU_PING_THROTTLE_MS)
}

/// Records the send time of a DAU ping. Best-effort: telemetry must never
/// fail a command when the state dir is unwritable.
fn record_dau_ping_sent(now_ms: u128) {
    if let Ok(path) = get_last_dau_ts_path() {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).ok();
        }
        fs::write(path, now_ms.to_string()).ok();
    }
}

/// Collects the environment properties shared by analytics events.
fn environment_props(
    app_version: &str
) -> serde_json::Map<String, serde_json::Value> {
    let platform = zoi_core::utils::get_platform()
        .unwrap_or_else(|_| "unknown-unknown".into());
    let mut parts = platform.split('-');
    let os = parts.next().unwrap_or("unknown");
    let arch = parts.next().unwrap_or("unknown");
    let mut map = serde_json::Map::new();
    map.insert("app_version".into(), app_version.into());
    map.insert("os".into(), os.into());
    map.insert("arch".into(), arch.into());
    map.insert(
        "distro".into(),
        zoi_core::utils::get_linux_distribution().into()
    );
    map.insert(
        "shell".into(),
        zoi_core::utils::get_current_shell()
            .map(|s| s.to_string())
            .into()
    );
    map.insert("environment".into(), resolve_environment().into());
    map
}

/// Queues the daily active-user ping for `PostHog` delivery.
///
/// This is the only per-command analytics left: a bare ping carrying no
/// command identity (no command name, no duration, no package data) - just
/// the anonymous client ID plus environment properties. `PostHog` derives
/// DAU/WAU/MAU from the `distinct_id`, so one ping per 24 hours is enough.
/// Per-action analytics (install/uninstall package events) are queued
/// separately by [`posthog_capture_event`]; failures go to Sentry via
/// [`sentry_capture_error`] instead, keeping usage analytics separate from
/// error tracking.
///
/// Returns `Ok(false)` without queueing anything when telemetry is
/// opted-out, the build has no `PostHog` key, running as `zoi-mini`, inside the
/// flusher child itself, or when a ping was already queued within the last 24
/// hours. Offline commands are queued and delivered once back online.
///
/// # Errors
///
/// Returns an error when the configuration cannot be read or the ping cannot
/// be appended to the delivery queue.
pub fn posthog_capture_dau_ping() -> Result<bool, Box<dyn Error>> {
    let config = zoi_core::config::read_config()?;
    if !config.telemetry_enabled {
        return Ok(false);
    }
    if zoi_core::utils::is_mini_mode() || queue::is_flusher_child() {
        return Ok(false);
    }

    if resolve_posthog_key().trim().is_empty() {
        return Ok(false);
    }

    let client_id = ensure_client_id()?;
    let now_ms =
        u128::from(jiff::Timestamp::now().as_millisecond().unsigned_abs());
    if dau_ping_throttled(now_ms) {
        return Ok(false);
    }

    let props = environment_props(env!("CARGO_PKG_VERSION"));

    // - Local I/O only: the detached flusher delivers after this process exits,
    //   so even a stalled network cannot delay the command.
    queue::enqueue("dau", client_id.as_str(), &props)?;
    record_dau_ping_sent(now_ms);
    queue::spawn_flusher();
    Ok(true)
}

/// Reports a command failure to Sentry for error tracking.
///
/// This is a no-op when Sentry is not initialized (opted-out, offline,
/// unconfigured, or `zoi-mini`). The full error chain is attached, without the
/// credentials and queries of URLs and with `~` for the home directory (see
/// [`redact`]); other local paths may remain.
///
/// Note: the event is sent when the session ends. On the normal return path
/// the [`TelemetryGuards`] drop sends it, but code that ends the process via
/// `std::process::exit` must call [`shutdown_sentry`] first, otherwise the
/// event is lost.
pub fn sentry_capture_error(command: &str, error: &dyn Error) {
    if !telemetry_enabled()
        || zoi_core::offline::is_offline()
        || zoi_core::utils::is_mini_mode()
    {
        return;
    }
    let mut error_chain = format!("{error}");
    let mut source = error.source();
    while let Some(cause) = source {
        use std::fmt::Write as _;
        let _ = writeln!(error_chain, "\nCaused by: {cause}");
        source = cause.source();
    }
    sentry::capture_message(&error_chain, &[("command", command)]);
}

/// Ends the Sentry session and sends it with the captured events.
///
/// Must be called before any `std::process::exit`, which skips destructors
/// and would otherwise abandon captured events (notably the failure report
/// from [`sentry_capture_error`]). This also sends the release-health
/// session, so the invocation is counted even on the error path. Waits at
/// most 2 seconds so a stalled network can never hang the CLI. Returns
/// `true` when everything was delivered in time, `false` on failure,
/// timeout, or when Sentry was never initialized.
pub fn shutdown_sentry() -> bool {
    sentry::close(std::time::Duration::from_secs(2))
}

#[cfg(test)]
mod tests {
    use super::{DAU_PING_THROTTLE_MS, is_throttled_since};

    #[test]
    fn throttle_window_is_24_hours() {
        assert_eq!(DAU_PING_THROTTLE_MS, 24 * 60 * 60 * 1000);
    }

    #[test]
    fn missing_timestamp_is_never_throttled() {
        assert!(!is_throttled_since(None, 1_700_000_000_000));
    }

    #[test]
    fn recent_send_is_throttled() {
        let now = 1_700_000_000_000;
        assert!(is_throttled_since(Some(now - 1_000), now));
        assert!(is_throttled_since(Some(now), now));
    }

    #[test]
    fn stale_send_is_not_throttled() {
        let now = 1_700_000_000_000;
        assert!(!is_throttled_since(Some(now - DAU_PING_THROTTLE_MS), now));
        assert!(!is_throttled_since(
            Some(now - DAU_PING_THROTTLE_MS - 1),
            now
        ));
    }

    #[test]
    fn future_timestamp_is_throttled() {
        // Clock skew between the write and the read must not cause a send
        // storm: a timestamp ahead of now saturates to zero elapsed.
        assert!(is_throttled_since(
            Some(1_700_000_000_001),
            1_700_000_000_000
        ));
    }
}
