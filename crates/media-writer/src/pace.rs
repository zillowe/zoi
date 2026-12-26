//! How fast something goes, and how long it takes still.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use zoi_media::job::{Progress, Step};

/// The time that is looked back on.
const WINDOW: Duration = Duration::from_secs(10);

/// The time after which something can be said.
const ENOUGH: Duration = Duration::from_secs(3);

/// How far a job was in the last seconds.
#[derive(Debug, Clone, Default)]
pub struct Pace {
    /// The step it is at. Each has a speed of its own.
    step: Option<Step>,
    /// When it was how far.
    seen: VecDeque<(Instant, u64)>,
    /// How far it is.
    now: Progress
}

impl Pace {
    /// How far it was when last looked at.
    #[must_use]
    pub fn progress(&self) -> Progress {
        self.now
    }

    /// Notes that it is so far at `at`.
    pub fn note(&mut self, at: Instant, progress: Progress) {
        // Fewer bytes than before: it began again.
        if self.step != Some(progress.step) || progress.done < self.now.done {
            self.seen.clear();
            self.step = Some(progress.step);
        }
        self.now = progress;
        self.seen.push_back((at, progress.done));
        while self
            .seen
            .front()
            .is_some_and(|(then, _)| at.duration_since(*then) > WINDOW)
        {
            self.seen.pop_front();
        }
    }

    /// How long the step takes still, once that can be told.
    #[must_use]
    pub fn left(&self) -> Option<Duration> {
        let (first, before) = self.seen.front()?;
        let (last, now) = self.seen.back()?;
        let time = last.duration_since(*first);
        let bytes = now.checked_sub(*before).filter(|bytes| *bytes > 0)?;
        let rest = self.now.total.checked_sub(*now)?;
        if time < ENOUGH || self.now.total == 0 {
            return None;
        }
        let millis = time.as_millis() * u128::from(rest) / u128::from(bytes);
        Some(Duration::from_millis(u64::try_from(millis).ok()?))
    }
}

/// How far `progress` is, from 0 to 100, when that is known.
#[must_use]
pub fn percent(progress: Progress) -> Option<u8> {
    let whole = u128::from(progress.total);
    let part = u128::from(progress.done.min(progress.total)) * 100;
    u8::try_from(part.checked_div(whole)?).ok()
}

/// A time as people say it: "about 3 minutes left".
#[must_use]
pub fn left(time: Duration) -> String {
    let minutes = (time.as_secs() + 30) / 60;
    let of = |count: u64, unit: &str| {
        let s = if count == 1 { "" } else { "s" };
        format!("{count} {unit}{s}")
    };
    match (minutes / 60, minutes % 60) {
        _ if time.as_secs() < 10 => "a few seconds left".to_string(),
        _ if time.as_secs() < 55 => "less than a minute left".to_string(),
        (0, minutes) => format!("about {} left", of(minutes, "minute")),
        (hours, 0) => format!("about {} left", of(hours, "hour")),
        (hours, minutes) => format!(
            "about {} and {} left",
            of(hours, "hour"),
            of(minutes, "minute")
        )
    }
}

/// Bytes as people read them, and as they are written on USB drives:
/// `2.9 GB`, `32 GB`.
#[must_use]
pub fn size(bytes: u64) -> String {
    /// The units from the largest, with their bytes.
    const UNITS: [(&str, u64); 4] = [
        ("TB", 1_000_000_000_000),
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
        ("KB", 1000)
    ];
    for (at, (name, unit)) in UNITS.iter().enumerate() {
        // What rounds up to one of this unit is one of it, not 1000 of the
        // next.
        let next = UNITS.get(at + 1).map_or(1, |(_, next)| *next);
        if bytes + next / 2 < *unit {
            continue;
        }
        let tenths = (bytes + unit / 20) / (unit / 10);
        // Small numbers matter to the tenth, where drives and images are
        // compared.
        if tenths < 100 && !tenths.is_multiple_of(10) && *unit > 1_000_000 {
            return format!("{}.{} {name}", tenths / 10, tenths % 10);
        }
        return format!("{} {name}", (bytes + unit / 2) / unit);
    }
    format!("{bytes} B")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// So many bytes written of 1000.
    fn at(done: u64) -> Progress {
        Progress {
            step: Step::Writing,
            done,
            total: 1000
        }
    }

    #[test]
    fn the_time_left_goes_by_the_last_seconds() {
        let start = Instant::now();
        let second = |s| start + Duration::from_secs(s);
        let mut pace = Pace::default();
        pace.note(second(0), at(0));
        assert_eq!(pace.left(), None);
        // The first bytes only went into the drive's cache.
        pace.note(second(1), at(500));
        assert_eq!(pace.left(), None);
        for s in 2..=12 {
            pace.note(second(s), at(500 + (s - 1) * 10));
        }
        // 390 bytes at 10 a second.
        assert_eq!(pace.left(), Some(Duration::from_secs(39)));
        // Reading back is another matter.
        pace.note(
            second(13),
            Progress {
                step: Step::ReadingBack,
                done: 5,
                total: 1000
            }
        );
        assert_eq!(pace.left(), None);
        assert_eq!(pace.progress().step, Step::ReadingBack);
        // One that stands still has no end.
        for s in 14..40 {
            pace.note(
                second(s),
                Progress {
                    step: Step::ReadingBack,
                    done: 5,
                    total: 1000
                }
            );
        }
        assert_eq!(pace.left(), None);
    }

    #[test]
    fn a_part_is_a_percentage() {
        assert_eq!(percent(at(0)), Some(0));
        assert_eq!(percent(at(999)), Some(99));
        assert_eq!(percent(at(2000)), Some(100));
        assert_eq!(percent(Progress::default()), None);
    }

    #[test]
    fn times_are_said_roughly() {
        for (seconds, said) in [
            (3, "a few seconds left"),
            (40, "less than a minute left"),
            (58, "about 1 minute left"),
            (170, "about 3 minutes left"),
            (3600, "about 1 hour left"),
            (4800, "about 1 hour and 20 minutes left"),
            (7260, "about 2 hours and 1 minute left")
        ] {
            assert_eq!(left(Duration::from_secs(seconds)), said);
        }
    }

    #[test]
    fn sizes_are_as_on_the_drives() {
        for (bytes, said) in [
            (0, "0 B"),
            (999, "999 B"),
            (4600, "5 KB"),
            (512_000_000, "512 MB"),
            (999_700_000, "1 GB"),
            (2_000_000_000, "2 GB"),
            (2_900_000_000, "2.9 GB"),
            (9_990_000_000, "10 GB"),
            (31_914_983_424, "32 GB"),
            (999_900_000_000, "1 TB"),
            (2_000_398_934_016, "2 TB")
        ] {
            assert_eq!(size(bytes), said, "{bytes}");
        }
    }
}
