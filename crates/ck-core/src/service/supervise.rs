//! Restart on crash (D39): whether a crashed service is started again, and
//! after how long.
//!
//! This module is the pure policy. The manager decides what counts as a
//! crash (an owned child that ran at least [`RestartPolicy::min_uptime`],
//! exited non-zero or by a signal, with no stop in progress, while the user
//! wants it running) and asks [`RestartPolicy::decide`] what to do.

use std::time::{Duration, Instant};

/// How a service is restarted after a crash. Carried by each
/// [`ServiceSpec`](super::spec::ServiceSpec).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPolicy {
    /// A service must have been `running` this long for its exit to count
    /// as a crash; an earlier exit is a broken service, not a crash.
    pub min_uptime: Duration,
    /// The delay before the first restart in the window; each further one
    /// doubles it.
    pub first_delay: Duration,
    /// The most restarts in any `window`; the next crash gives up.
    pub max_in_window: u32,
    pub window: Duration,
}

impl RestartPolicy {
    /// 10 s of uptime; restarts after 1, 2, 4, 8 and 16 s; at most 5 in any
    /// 10 minutes.
    pub const PRODUCTION: Self = Self {
        min_uptime: Duration::from_secs(10),
        first_delay: Duration::from_secs(1),
        max_in_window: 5,
        window: Duration::from_secs(10 * 60),
    };

    /// What to do after a crash at `now`. `history` holds when each earlier
    /// restart since the user last started or stopped the service was
    /// scheduled; only those inside the window count.
    pub fn decide(&self, history: &[Instant], now: Instant) -> Decision {
        let recent = self.recent(history, now);
        if recent >= self.max_in_window {
            return Decision::GiveUp;
        }
        let factor = 1u32.checked_shl(recent).unwrap_or(u32::MAX);
        Decision::Wait(self.first_delay.saturating_mul(factor))
    }

    /// How many of `history` fall inside the window ending at `now`.
    pub fn recent(&self, history: &[Instant], now: Instant) -> u32 {
        let count = history
            .iter()
            .filter(|at| now.saturating_duration_since(**at) < self.window)
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Why the policy cannot be used, if it cannot: a zero delay or window
    /// would restart without pause.
    pub fn problem(&self) -> Option<&'static str> {
        if self.first_delay.is_zero() {
            Some("the first restart delay is 0")
        } else if self.window.is_zero() {
            Some("the restart window is 0")
        } else {
            None
        }
    }
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self::PRODUCTION
    }
}

/// What [`RestartPolicy::decide`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Start it again after this delay.
    Wait(Duration),
    /// Too many crashes in the window: leave it `failed`.
    GiveUp,
}

/// A duration as the log and the give-up reason show it: whole minutes as
/// `10 minutes`, anything else in seconds (`16 s`, `0.2 s`).
pub fn describe(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 && seconds.is_multiple_of(60) && duration.subsec_nanos() == 0 {
        match seconds / 60 {
            1 => "1 minute".to_owned(),
            minutes => format!("{minutes} minutes"),
        }
    } else {
        format!("{} s", duration.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn the_delays_double_up_to_the_cap_within_the_window() {
        let policy = RestartPolicy::PRODUCTION;
        let start = Instant::now();
        let mut history = Vec::new();
        let mut delays = Vec::new();
        for n in 0..5 {
            let now = start + SECOND * n;
            match policy.decide(&history, now) {
                Decision::Wait(delay) => delays.push(delay.as_secs()),
                Decision::GiveUp => panic!("gave up after {n} restarts"),
            }
            history.push(now);
        }
        assert_eq!(delays, [1, 2, 4, 8, 16]);
        assert_eq!(
            policy.decide(&history, start + SECOND * 5),
            Decision::GiveUp
        );
    }

    #[test]
    fn restarts_older_than_the_window_no_longer_count() {
        let policy = RestartPolicy::PRODUCTION;
        let start = Instant::now();
        let history: Vec<_> = (0..5).map(|n| start + SECOND * n).collect();
        // The first restart leaves the window: one slot is free again, at
        // the delay of the fifth.
        let later = start + policy.window;
        assert_eq!(policy.recent(&history, later), 4);
        assert_eq!(policy.decide(&history, later), Decision::Wait(SECOND * 16));
        // All of them left it: the backoff starts again at 1 s.
        let much_later = start + policy.window + SECOND * 5;
        assert_eq!(policy.decide(&history, much_later), Decision::Wait(SECOND));
    }

    #[test]
    fn durations_read_as_minutes_or_seconds() {
        assert_eq!(describe(Duration::from_secs(600)), "10 minutes");
        assert_eq!(describe(Duration::from_secs(60)), "1 minute");
        assert_eq!(describe(Duration::from_secs(16)), "16 s");
        assert_eq!(describe(Duration::from_millis(200)), "0.2 s");
        assert_eq!(describe(Duration::from_secs(90)), "90 s");
    }
}
