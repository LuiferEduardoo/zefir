//! Exponential backoff for automatic restarts.

use std::time::Duration;

use crate::Timestamp;

/// Doubles the wait after every attempt, from `initial` up to `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    attempts: u32,
    next_allowed: Option<Timestamp>,
}

impl Backoff {
    /// A backoff that allows the first attempt immediately.
    #[must_use]
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max: max.max(initial),
            attempts: 0,
            next_allowed: None,
        }
    }

    /// `true` if an attempt may run at `now`.
    #[must_use]
    pub fn ready(&self, now: Timestamp) -> bool {
        self.next_allowed.is_none_or(|t| now >= t)
    }

    /// Records an attempt at `now` and returns the wait before the next one.
    pub fn record_attempt(&mut self, now: Timestamp) -> Duration {
        let factor = 2u32.saturating_pow(self.attempts.min(31));
        let wait = self.initial.saturating_mul(factor).min(self.max);
        self.attempts = self.attempts.saturating_add(1);
        self.next_allowed = Some(now.saturating_add(wait));
        wait
    }

    /// Attempts since the last reset.
    #[must_use]
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// Forgets every attempt (after the target recovered).
    pub fn reset(&mut self) {
        self.attempts = 0;
        self.next_allowed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_up_to_the_maximum_and_resets() {
        let t = |s: i64| Timestamp::from_millis(s * 1_000);
        let mut b = Backoff::new(Duration::from_secs(30), Duration::from_secs(100));
        assert!(b.ready(t(0)));
        assert_eq!(b.record_attempt(t(0)), Duration::from_secs(30));
        assert!(!b.ready(t(29)));
        assert!(b.ready(t(30)));
        assert_eq!(b.record_attempt(t(30)), Duration::from_secs(60));
        assert_eq!(b.record_attempt(t(90)), Duration::from_secs(100));
        assert_eq!(b.record_attempt(t(190)), Duration::from_secs(100));
        assert_eq!(b.attempts(), 4);
        b.reset();
        assert!(b.ready(t(191)));
        assert_eq!(b.record_attempt(t(191)), Duration::from_secs(30));
    }
}
