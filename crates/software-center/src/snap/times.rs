//! When snapd looks for newer versions of the snaps and installs them.

use jiff::Timestamp;
use serde::Deserialize;

use super::answers::{is_to_come, line};

/// How often snapd does it, of what can be chosen here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Often {
    /// As it comes: four times a day.
    Usual,
    /// Once a day.
    Evening,
    /// Once a week.
    Week,
    /// Once a month.
    Month
}

/// The times that snapd has when nobody chose any.
const USUAL: &str = "00:00~24:00/4";

impl Often {
    /// All of them, the most often first.
    pub const ALL: [Self; 4] =
        [Self::Usual, Self::Evening, Self::Week, Self::Month];

    /// What snapd is told for it, nothing for its own times.
    #[must_use]
    pub fn timer(self) -> Option<&'static str> {
        match self {
            Self::Usual => None,
            Self::Evening => Some("19:00~23:00"),
            Self::Week => Some("sat"),
            Self::Month => Some("sat1")
        }
    }

    /// It in words, for the end of a sentence.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Usual => "several times a day",
            Self::Evening => "every evening",
            Self::Week => "once a week",
            Self::Month => "once a month"
        }
    }
}

/// The times as snapd tells them.
#[derive(Debug, Deserialize)]
pub(super) struct Told {
    /// When it does it.
    #[serde(default)]
    timer: String,
    /// The same, set in the way of old versions.
    #[serde(default)]
    schedule: String,
    /// When it does it next.
    #[serde(default)]
    next: String,
    /// Until when it does not.
    #[serde(default)]
    hold: String
}

/// When snapd updates the snaps by itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Times {
    /// The times that were set, if any.
    timer: Option<String>,
    /// When it is the next time, if that is known.
    pub next: Option<Timestamp>,
    /// Whether it does not do it at all for now.
    pub paused: bool
}

impl Times {
    /// What `told` says.
    pub(super) fn of(told: &Told) -> Self {
        let timer = [&told.timer, &told.schedule]
            .into_iter()
            .map(|timer| line(timer))
            .find(|timer| !timer.is_empty() && timer != USUAL);
        Self {
            timer,
            next: told.next.parse().ok(),
            paused: is_to_come(&told.hold)
        }
    }

    /// Which of the choices it is, or the times that were set elsewhere.
    ///
    /// # Errors
    ///
    /// Returns those times, as snapd writes them.
    pub fn often(&self) -> Result<Often, &str> {
        let timer = self.timer.as_deref();
        Often::ALL
            .into_iter()
            .find(|often| often.timer() == timer)
            .ok_or_else(|| timer.unwrap_or_default())
    }

    /// What there is to say of one of the snaps.
    #[must_use]
    pub fn of_one(&self) -> String {
        if self.paused {
            "Updates of all snaps are paused.".to_string()
        } else {
            format!("Snap updates it by itself, {}.", self.words())
        }
    }

    /// How often it is, for the end of a sentence.
    #[must_use]
    pub fn words(&self) -> &'static str {
        self.often()
            .map_or("at the times that were set", Often::words)
    }
}
