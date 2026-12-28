//! The services of a snap: programs in it that run in the background.

use serde::Deserialize;
use serde_json::Value;

use super::answers::some;
use super::rights::is_end;

/// One of the services of a snap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Its name in the snap.
    pub name: String,
    /// Whether everybody who is logged in has one of their own.
    pub mine: bool,
    /// Whether it is turned on.
    pub on: bool,
    /// Whether it runs now.
    pub runs: bool,
    /// Whether it is only started when something needs it.
    pub waits: bool
}

/// What is done to a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Does {
    /// It is turned on, and started.
    Start,
    /// It is turned off, and stopped.
    Stop,
    /// It is stopped and started again.
    Restart
}

impl Does {
    /// What snapd calls it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart"
        }
    }

    /// What snapd calls that it stays so after the next start of the
    /// computer.
    #[must_use]
    pub fn for_good(self) -> Option<&'static str> {
        match self {
            Self::Start => Some("enable"),
            Self::Stop => Some("disable"),
            Self::Restart => None
        }
    }
}

/// A program of a snap as snapd describes it.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Told {
    /// The snap's name.
    #[serde(default)]
    snap: String,
    /// Its name.
    name: String,
    /// What kind of service it is, if it is one.
    #[serde(default)]
    daemon: String,
    /// `user` for one that everybody has of their own.
    #[serde(default)]
    daemon_scope: String,
    /// Whether it is turned on.
    #[serde(default)]
    enabled: bool,
    /// Whether it runs.
    #[serde(default)]
    active: bool,
    /// What starts it when it is needed.
    #[serde(default)]
    activators: Vec<Activator>
}

/// What starts a service when it is needed, as snapd describes it.
#[derive(Deserialize)]
struct Activator {
    /// Whether it is turned on.
    #[serde(default)]
    enabled: bool
}

/// The services of the snap `name` in the list `told`.
pub(crate) fn services(
    told: Value,
    name: &str
) -> serde_json::Result<Vec<Service>> {
    Ok(some::<Told>(told)?
        .into_iter()
        .filter(|one| {
            one.snap == name && !one.daemon.is_empty() && is_end(&one.name)
        })
        .map(|one| {
            let waits = one.activators.iter().any(|by| by.enabled);
            Service {
                name: one.name,
                mine: one.daemon_scope == "user",
                on: one.enabled || waits,
                runs: one.active,
                waits
            }
        })
        .collect())
}

impl Service {
    /// How it is, in a sentence.
    #[must_use]
    pub fn state(&self) -> &'static str {
        match (self.on, self.runs) {
            (true, true) => "It runs.",
            (true, false) if self.waits => "It starts when something needs it.",
            (true, false) => "It is turned on, but does not run now.",
            (false, true) => "It runs, but not after the next restart.",
            (false, false) => {
                "It is turned off. The snap may not work fully without it."
            }
        }
    }
}
