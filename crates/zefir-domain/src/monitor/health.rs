//! Continuous health checks: the per-service health state machine.

use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use crate::ports::ProbeOutcome;
use crate::{ProbeSpec, Timestamp, ValidationError};

/// The health of a running service, as seen by its probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HealthState {
    /// Not enough probe results yet (just started, just deployed, just restarted).
    #[default]
    Unknown,
    /// The last `healthy_threshold` probes succeeded.
    Healthy,
    /// The last `unhealthy_threshold` probes failed.
    Unhealthy,
}

impl HealthState {
    /// Every state.
    pub const ALL: [Self; 3] = [Self::Unknown, Self::Healthy, Self::Unhealthy];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Healthy => "healthy",
            Self::Unhealthy => "unhealthy",
        }
    }
}

impl fmt::Display for HealthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HealthState {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|state| state.as_str() == s)
            .ok_or_else(|| ValidationError::new("health state", s, "unknown state"))
    }
}

/// A change of [`HealthState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthTransition {
    /// Previous state.
    pub from: HealthState,
    /// New state.
    pub to: HealthState,
    /// When the deciding probe completed.
    pub at: Timestamp,
    /// The last probe failure (for transitions to [`HealthState::Unhealthy`]).
    pub reason: Option<String>,
}

/// Tracks the health of one service from consecutive probe results.
///
/// - `Unknown`/`Healthy` → `Unhealthy` after `unhealthy_threshold` consecutive
///   failures;
/// - `Unknown`/`Unhealthy` → `Healthy` after `healthy_threshold` consecutive
///   successes (the recovery threshold).
///
/// A single result never flips the state on its own unless the threshold is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthTracker {
    healthy_threshold: NonZeroU32,
    unhealthy_threshold: NonZeroU32,
    state: HealthState,
    since: Timestamp,
    successes: u32,
    failures: u32,
    last_checked: Option<Timestamp>,
    last_error: Option<String>,
}

impl HealthTracker {
    /// A tracker in [`HealthState::Unknown`] using the thresholds of `spec`.
    #[must_use]
    pub fn new(spec: &ProbeSpec, at: Timestamp) -> Self {
        Self::with_thresholds(spec.healthy_threshold, spec.unhealthy_threshold, at)
    }

    /// A tracker in [`HealthState::Unknown`] with explicit thresholds.
    #[must_use]
    pub fn with_thresholds(
        healthy_threshold: NonZeroU32,
        unhealthy_threshold: NonZeroU32,
        at: Timestamp,
    ) -> Self {
        Self {
            healthy_threshold,
            unhealthy_threshold,
            state: HealthState::Unknown,
            since: at,
            successes: 0,
            failures: 0,
            last_checked: None,
            last_error: None,
        }
    }

    /// Records one probe result; returns the transition it caused, if any.
    pub fn observe(&mut self, outcome: &ProbeOutcome, at: Timestamp) -> Option<HealthTransition> {
        self.last_checked = Some(at);
        let target = match outcome {
            ProbeOutcome::Healthy => {
                self.successes = self.successes.saturating_add(1);
                self.failures = 0;
                (self.successes >= self.healthy_threshold.get()).then_some(HealthState::Healthy)
            }
            ProbeOutcome::Unhealthy(reason) => {
                self.failures = self.failures.saturating_add(1);
                self.successes = 0;
                self.last_error = Some(reason.clone());
                (self.failures >= self.unhealthy_threshold.get()).then_some(HealthState::Unhealthy)
            }
        };
        let to = target.filter(|to| *to != self.state)?;
        let transition = HealthTransition {
            from: self.state,
            to,
            at,
            reason: (to == HealthState::Unhealthy)
                .then(|| self.last_error.clone())
                .flatten(),
        };
        self.state = to;
        self.since = at;
        Some(transition)
    }

    /// Forgets every result (after a deployment, restart or stop) and returns to
    /// [`HealthState::Unknown`] without reporting a transition.
    pub fn reset(&mut self, at: Timestamp) {
        *self = Self::with_thresholds(self.healthy_threshold, self.unhealthy_threshold, at);
    }

    /// The current state.
    #[must_use]
    pub fn state(&self) -> HealthState {
        self.state
    }

    /// When the current state began.
    #[must_use]
    pub fn since(&self) -> Timestamp {
        self.since
    }

    /// When the last probe completed.
    #[must_use]
    pub fn last_checked(&self) -> Option<Timestamp> {
        self.last_checked
    }

    /// The last probe failure, if any probe failed since the last reset.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Consecutive failed probes.
    #[must_use]
    pub fn consecutive_failures(&self) -> u32 {
        self.failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_millis(secs * 1_000)
    }

    fn fail() -> ProbeOutcome {
        ProbeOutcome::Unhealthy("HTTP 500".into())
    }

    fn tracker() -> HealthTracker {
        HealthTracker::new(&ProbeSpec::tcp(), at(0))
    }

    #[test]
    fn becomes_healthy_after_the_recovery_threshold() {
        let mut t = tracker();
        assert_eq!(t.observe(&ProbeOutcome::Healthy, at(5)), None);
        assert_eq!(t.observe(&ProbeOutcome::Healthy, at(10)), None);
        let tr = t.observe(&ProbeOutcome::Healthy, at(15)).unwrap();
        assert_eq!(
            (tr.from, tr.to),
            (HealthState::Unknown, HealthState::Healthy)
        );
        assert_eq!(tr.reason, None);
        assert_eq!(t.since(), at(15));
        // Further successes do not report anything.
        assert_eq!(t.observe(&ProbeOutcome::Healthy, at(20)), None);
    }

    #[test]
    fn needs_consecutive_failures_to_become_unhealthy() {
        let mut t = tracker();
        for s in [5, 10, 15] {
            t.observe(&ProbeOutcome::Healthy, at(s));
        }
        assert_eq!(t.observe(&fail(), at(20)), None);
        assert_eq!(t.observe(&fail(), at(25)), None);
        // A success in between resets the failure count.
        assert_eq!(t.observe(&ProbeOutcome::Healthy, at(30)), None);
        assert_eq!(t.observe(&fail(), at(35)), None);
        assert_eq!(t.observe(&fail(), at(40)), None);
        assert_eq!(t.consecutive_failures(), 2);
        let tr = t.observe(&fail(), at(45)).unwrap();
        assert_eq!(
            (tr.from, tr.to),
            (HealthState::Healthy, HealthState::Unhealthy)
        );
        assert_eq!(tr.reason.as_deref(), Some("HTTP 500"));
        assert_eq!(t.state(), HealthState::Unhealthy);
        assert_eq!(t.last_error(), Some("HTTP 500"));
    }

    #[test]
    fn recovers_only_after_the_healthy_threshold() {
        let mut t =
            HealthTracker::with_thresholds(NonZeroU32::new(2).unwrap(), NonZeroU32::MIN, at(0));
        let down = t.observe(&fail(), at(1)).unwrap();
        assert_eq!(down.from, HealthState::Unknown);
        assert_eq!(t.observe(&ProbeOutcome::Healthy, at(2)), None);
        assert_eq!(t.state(), HealthState::Unhealthy);
        let up = t.observe(&ProbeOutcome::Healthy, at(3)).unwrap();
        assert_eq!(
            (up.from, up.to),
            (HealthState::Unhealthy, HealthState::Healthy)
        );
    }

    #[test]
    fn reset_returns_to_unknown_silently() {
        let mut t = tracker();
        for s in 0..3 {
            t.observe(&fail(), at(s));
        }
        assert_eq!(t.state(), HealthState::Unhealthy);
        t.reset(at(100));
        assert_eq!(t.state(), HealthState::Unknown);
        assert_eq!(t.since(), at(100));
        assert_eq!(t.last_checked(), None);
        assert_eq!(t.consecutive_failures(), 0);
    }

    #[test]
    fn states_round_trip() {
        for state in HealthState::ALL {
            assert_eq!(state.as_str().parse::<HealthState>().unwrap(), state);
        }
        assert!("sick".parse::<HealthState>().is_err());
    }
}
