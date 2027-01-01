//! Restart on crash (D39): the pure policy. The manager decides what counts as a crash.

use std::time::{Duration, Instant};

/// How a service is restarted after a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPolicy {
    /// A shorter run is a broken service, not a crash.
    pub min_uptime: Duration,
    /// Doubles each restart.
    pub first_delay: Duration,
    pub max_in_window: u32,
    pub window: Duration,
}

impl RestartPolicy {
    /// Delays 1 to 16 s; at most 5 per 10 minutes.
    pub const PRODUCTION: Self = Self {
        min_uptime: Duration::from_secs(10),
        first_delay: Duration::from_secs(1),
        max_in_window: 5,
        window: Duration::from_secs(10 * 60),
    };

    /// `history` is the earlier restarts since the last user action; only those in the window
    /// count.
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

    /// A zero delay or window would restart without pause.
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
    Wait(Duration),
    GiveUp,
}

/// Whole minutes, else seconds.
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
        // The first restart left the window: one slot free.
        let later = start + policy.window;
        assert_eq!(policy.recent(&history, later), 4);
        assert_eq!(policy.decide(&history, later), Decision::Wait(SECOND * 16));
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
