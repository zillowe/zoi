//! What a service manager says about a unit, in words all managers share.

use std::path::PathBuf;

use serde::Serialize;

/// What a unit does right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// It runs (or did its work and counts as active, or waits for the
    /// event it is there for, as sockets and timers do).
    Running,
    /// It is being started.
    Starting,
    /// It is being stopped.
    Stopping,
    /// It does not run.
    Stopped,
    /// It ended with an error, or could not be started.
    Failed,
    /// Nobody can tell: no such unit, or its manager does not run.
    #[default]
    Unknown
}

impl State {
    /// The word shown for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Starting => "starting",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::Unknown => "unknown"
        }
    }
}

/// Whether a unit starts by itself, at boot or login.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AtBoot {
    /// It does.
    Enabled,
    /// It does not, but can be enabled.
    Disabled,
    /// It cannot be enabled: other units start it when they need it.
    OnDemand,
    /// It cannot be started at all.
    Blocked,
    /// Nobody can tell.
    #[default]
    Unknown
}

impl AtBoot {
    /// The words shown for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::OnDemand => "on demand",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown"
        }
    }
}

/// The state of one unit. What a manager does not know stays empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UnitStatus {
    /// The unit's real name.
    pub unit: String,
    /// Its description.
    pub description: String,
    /// What it does right now.
    pub state: State,
    /// The manager's own word for the state (`listening`, `exited`).
    pub detail: String,
    /// Since when it is in that state, in seconds since 1970.
    pub since: Option<i64>,
    /// Whether it starts by itself.
    pub enabled: AtBoot,
    /// Its main process.
    pub pid: Option<u32>,
    /// The memory it uses, in bytes.
    pub memory: Option<u64>,
    /// The code it ended with, if it failed.
    pub exit_code: Option<i32>,
    /// The file that defines it.
    pub file: Option<PathBuf>,
    /// Files that change parts of that definition.
    pub overrides: Vec<PathBuf>,
    /// The units it cannot run without.
    pub needs: Vec<String>,
    /// The units started with it, if they are there.
    pub wants: Vec<String>,
    /// The sockets, timers and paths that start it.
    pub started_by: Vec<String>,
    /// The units it starts.
    pub starts: Vec<String>,
    /// Whether it can read its configuration again without a restart.
    #[serde(skip)]
    pub can_reload: bool,
    /// Whether it refuses to be stopped or restarted by hand.
    #[serde(skip)]
    pub refuses_stop: bool,
    /// Whether the manager has read an older version of its file.
    #[serde(skip)]
    pub outdated: bool,
    /// Whether the manager knows the unit.
    #[serde(skip)]
    pub loaded: bool
}

impl UnitStatus {
    /// The status of a unit nothing is known about.
    #[must_use]
    pub fn unknown(unit: &str) -> Self {
        Self {
            unit: unit.to_string(),
            ..Self::default()
        }
    }
}

/// A line a service logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    /// When, in seconds since 1970, if the log says.
    pub time: Option<i64>,
    /// What.
    pub message: String
}

/// Which log lines to show, and how.
#[derive(Debug, Clone, Default)]
pub struct LogQuery {
    /// How many of the last lines; the manager's module picks a number
    /// when it is not given.
    pub lines: Option<u32>,
    /// Keep showing new ones.
    pub follow: bool,
    /// Only those since a time (`today`, `10m`, `2026-12-01`).
    pub since: Option<String>,
    /// Only those since the system started.
    pub boot: bool,
    /// One JSON object per line.
    pub json: bool
}
