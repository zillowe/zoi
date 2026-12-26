//! Asking a registry's server again when a small request failed.
//!
//! A registry index stands on thousands of small requests, and under load a
//! server refuses some of them. Those are asked again after a pause. What
//! that may cost is bounded in three ways: the attempts of one request, the
//! time after the first failure in which requests are repeated at all, and
//! how many requests in a row may get no answer before the server is taken
//! for dead and not asked any more.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Error, anyhow};
use reqwest::StatusCode;
use reqwest::blocking::Response;
use reqwest::header::RETRY_AFTER;

/// The pause before the second attempt; it doubles with each further one.
const FIRST_PAUSE: Duration = Duration::from_millis(500);

/// How patient requests are.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Policy {
    /// The attempts one request gets.
    attempts: u32,
    /// The longest pause before another attempt. A server that asks for a
    /// longer one (`Retry-After`) is not asked again.
    longest_pause: Duration,
    /// How long after the first failure requests are still repeated. Later
    /// ones get one attempt.
    window: Duration,
    /// Whether a request that timed out is repeated.
    after_timeout: bool,
    /// After this many requests in a row without any answer (a timeout
    /// counts twice), nothing more is asked.
    dead_after: u32
}

impl Policy {
    /// For `zoi sync`: somebody is waiting, and what is missing is looked up
    /// again by the next sync.
    pub(crate) const SYNC: Self = Self {
        attempts: 3,
        longest_pause: Duration::from_secs(5),
        window: Duration::from_secs(20),
        after_timeout: false,
        dead_after: 4
    };

    /// For making a registry's index: every client makes up for what is
    /// missing in it.
    pub(crate) const GENERATE: Self = Self {
        attempts: 5,
        longest_pause: Duration::from_mins(1),
        window: Duration::from_mins(10),
        after_timeout: true,
        dead_after: 64
    };

    /// One attempt.
    pub(crate) const ONCE: Self = Self {
        attempts: 1,
        longest_pause: Duration::ZERO,
        window: Duration::ZERO,
        after_timeout: false,
        dead_after: u32::MAX
    };
}

/// Why an attempt failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// Another attempt would fail the same way.
    Final(Error),
    /// The server cannot answer right now, and may have said when to ask
    /// again.
    Busy(Error, Option<Duration>),
    /// There was no (whole) answer.
    Silent {
        /// What went wrong.
        error: Error,
        /// Whether it was waited for until the time was up.
        timed_out: bool
    }
}

impl Failure {
    /// The failure of a request without a whole answer, described by
    /// `error`.
    pub(crate) fn silent(cause: &reqwest::Error, error: Error) -> Self {
        Self::Silent {
            error,
            timed_out: cause.is_timeout()
        }
    }

    /// The failure that `response`'s status means, described by `error`.
    pub(crate) fn status(response: &Response, error: Error) -> Self {
        let status = response.status();
        let busy = status.is_server_error()
            || status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::REQUEST_TIMEOUT;
        if !busy {
            return Self::Final(error);
        }
        // Seconds; the other form, a date, is left to the usual pause.
        let asked = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok())
            .map(Duration::from_secs);
        Self::Busy(error, asked)
    }

    /// The error to give up with.
    fn into_error(self) -> Error {
        match self {
            Self::Final(error)
            | Self::Busy(error, _)
            | Self::Silent { error, .. } => error
        }
    }
}

/// The requests to one registry's server, which share a [`Policy`].
#[derive(Debug)]
pub(crate) struct Retries {
    /// How patient they are.
    policy: Policy,
    /// Until when they are repeated, set by the first failure.
    until: OnceLock<Instant>,
    /// Requests given up without an answer since the last answer.
    silent: AtomicU32
}

impl Retries {
    /// Requests that follow `policy`.
    pub(crate) const fn new(policy: Policy) -> Self {
        Self {
            policy,
            until: OnceLock::new(),
            silent: AtomicU32::new(0)
        }
    }

    /// Makes a request with `attempt`, again while it fails in a way that
    /// may pass.
    ///
    /// # Errors
    ///
    /// Returns the last attempt's error, or one that says the server is not
    /// asked any more.
    pub(crate) fn run<T>(
        &self,
        mut attempt: impl FnMut() -> Result<T, Failure>
    ) -> Result<T, Error> {
        let mut made = 0;
        loop {
            if self.silent.load(Ordering::Relaxed) >= self.policy.dead_after {
                return Err(anyhow!("the server does not answer"));
            }
            let failure = match attempt() {
                Ok(value) => {
                    self.silent.store(0, Ordering::Relaxed);
                    return Ok(value);
                }
                Err(failure) => failure
            };
            made += 1;
            if let Some(pause) = self.pause_after(&failure, made) {
                std::thread::sleep(pause);
                continue;
            }
            if let Failure::Silent { timed_out, .. } = &failure {
                let weight = if *timed_out { 2 } else { 1 };
                self.silent.fetch_add(weight, Ordering::Relaxed);
            } else {
                self.silent.store(0, Ordering::Relaxed);
            }
            return Err(failure.into_error());
        }
    }

    /// How long to wait before the attempt after number `made`, which ended
    /// in `failure`; `None` when there is to be none.
    fn pause_after(&self, failure: &Failure, made: u32) -> Option<Duration> {
        let asked = match failure {
            Failure::Final(_) => return None,
            Failure::Busy(_, asked) => *asked,
            Failure::Silent { timed_out, .. } => {
                if *timed_out && !self.policy.after_timeout {
                    return None;
                }
                None
            }
        };
        if made >= self.policy.attempts {
            return None;
        }
        let usual = FIRST_PAUSE.saturating_mul(1 << (made - 1).min(10));
        let pause = asked.unwrap_or(usual);
        if pause > self.policy.longest_pause {
            return None;
        }
        // Requests refused together do not come back together.
        let jitter = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| u64::from(now.subsec_nanos() % 250));
        let pause = pause + Duration::from_millis(jitter);
        let now = Instant::now();
        let until = self.until.get_or_init(|| now + self.policy.window);
        (now + pause <= *until).then_some(pause)
    }
}

#[cfg(test)]
mod tests {
    //! Tests for the bounds, without a server.

    use super::*;

    /// How many attempts a request that always fails with `failure` gets.
    fn attempts(retries: &Retries, failure: impl Fn() -> Failure) -> u32 {
        let mut made = 0;
        let result: Result<(), Error> = retries.run(|| {
            made += 1;
            Err(failure())
        });
        assert!(result.is_err());
        made
    }

    /// A server that asks to come back after `seconds`.
    fn busy(seconds: u64) -> Failure {
        Failure::Busy(anyhow!("busy"), Some(Duration::from_secs(seconds)))
    }

    /// No answer.
    fn silent(timed_out: bool) -> Failure {
        Failure::Silent {
            error: anyhow!("silent"),
            timed_out
        }
    }

    #[test]
    fn only_what_may_pass_is_repeated_and_not_for_long() {
        let retries = Retries::new(Policy::SYNC);
        assert_eq!(attempts(&retries, || busy(0)), 3);
        assert_eq!(
            attempts(&retries, || Failure::Final(anyhow!("forbidden"))),
            1
        );
        assert_eq!(attempts(&retries, || busy(3600)), 1, "asked for an hour");

        // Once the time for repeating is over, one attempt each.
        let late = Retries::new(Policy {
            window: Duration::ZERO,
            ..Policy::SYNC
        });
        assert_eq!(attempts(&late, || busy(1)), 1);
    }

    #[test]
    fn a_server_that_does_not_answer_is_not_asked_on() {
        // A sync waits for two timeouts, not for one per package.
        let retries = Retries::new(Policy::SYNC);
        let asked: u32 =
            (0..50).map(|_| attempts(&retries, || silent(true))).sum();
        assert_eq!(asked, 2);

        // One answer in between, even a refusal, shows that it is alive.
        let alive = Retries::new(Policy {
            attempts: 1,
            ..Policy::SYNC
        });
        for _ in 0..10 {
            for _ in 0..3 {
                assert_eq!(attempts(&alive, || silent(false)), 1);
            }
            assert_eq!(attempts(&alive, || busy(0)), 1);
        }
    }
}
