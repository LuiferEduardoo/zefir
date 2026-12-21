//! Crash-loop detection: too many unexpected container exits in a sliding window.

use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::time::Duration;

use crate::Timestamp;

/// When repeated crashes count as a crash loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrashLoopPolicy {
    /// Crashes within [`Self::window`] that start a crash loop (default 5).
    pub max_crashes: NonZeroU32,
    /// The sliding window (default 10 minutes). A crash loop ends once a full
    /// window passes without a crash.
    pub window: Duration,
}

impl Default for CrashLoopPolicy {
    fn default() -> Self {
        Self {
            max_crashes: NonZeroU32::MIN.saturating_add(4),
            window: Duration::from_secs(600),
        }
    }
}

/// What a [`CrashLoopDetector`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashLoopSignal {
    /// The container entered a crash loop. Reported once until it recovers.
    Started {
        /// Crashes counted in the window.
        crashes: u32,
    },
    /// No crash for a full window: the crash loop is over.
    Recovered,
}

/// Detects crash loops of one service from its crash timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashLoopDetector {
    policy: CrashLoopPolicy,
    crashes: VecDeque<Timestamp>,
    looping_since: Option<Timestamp>,
}

impl CrashLoopDetector {
    /// A detector with no history.
    #[must_use]
    pub fn new(policy: CrashLoopPolicy) -> Self {
        Self {
            policy,
            crashes: VecDeque::new(),
            looping_since: None,
        }
    }

    fn forget_before(&mut self, now: Timestamp) {
        while self
            .crashes
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.policy.window)
        {
            self.crashes.pop_front();
        }
    }

    /// Records an unexpected exit; returns [`CrashLoopSignal::Started`] when it
    /// starts a crash loop (never twice in the same loop).
    pub fn record_crash(&mut self, at: Timestamp) -> Option<CrashLoopSignal> {
        self.forget_before(at);
        self.crashes.push_back(at);
        let crashes = u32::try_from(self.crashes.len()).unwrap_or(u32::MAX);
        if self.looping_since.is_none() && crashes >= self.policy.max_crashes.get() {
            self.looping_since = Some(at);
            return Some(CrashLoopSignal::Started { crashes });
        }
        None
    }

    /// Re-evaluates at `now`; returns [`CrashLoopSignal::Recovered`] when a loop
    /// ended because no crash happened for a full window.
    pub fn tick(&mut self, now: Timestamp) -> Option<CrashLoopSignal> {
        self.forget_before(now);
        if self.looping_since.is_some() && self.crashes.is_empty() {
            self.looping_since = None;
            return Some(CrashLoopSignal::Recovered);
        }
        None
    }

    /// `true` while in a crash loop.
    #[must_use]
    pub fn is_looping(&self) -> bool {
        self.looping_since.is_some()
    }

    /// `true` when the detector holds no state worth keeping.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.crashes.is_empty() && self.looping_since.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_millis(secs * 1_000)
    }

    #[test]
    fn five_crashes_in_ten_minutes_start_a_loop_once() {
        let mut d = CrashLoopDetector::new(CrashLoopPolicy::default());
        for s in [0, 60, 120, 180] {
            assert_eq!(d.record_crash(at(s)), None);
        }
        assert_eq!(
            d.record_crash(at(240)),
            Some(CrashLoopSignal::Started { crashes: 5 })
        );
        assert!(d.is_looping());
        // Deduplicated until recovery.
        assert_eq!(d.record_crash(at(300)), None);
        assert_eq!(d.tick(at(310)), None);
    }

    #[test]
    fn crashes_outside_the_window_do_not_count() {
        let mut d = CrashLoopDetector::new(CrashLoopPolicy::default());
        for s in [0, 200, 400, 600] {
            assert_eq!(d.record_crash(at(s)), None);
        }
        // The crash at 0 left the window (600s) when the one at 650 arrives.
        assert_eq!(d.record_crash(at(650)), None);
        assert!(!d.is_looping());
        assert_eq!(
            d.record_crash(at(700)),
            Some(CrashLoopSignal::Started { crashes: 5 })
        );
    }

    #[test]
    fn recovers_after_a_quiet_window_and_can_loop_again() {
        let mut d = CrashLoopDetector::new(CrashLoopPolicy {
            max_crashes: NonZeroU32::new(2).unwrap(),
            window: Duration::from_secs(60),
        });
        d.record_crash(at(0));
        assert!(d.record_crash(at(10)).is_some());
        assert_eq!(d.tick(at(69)), None);
        assert_eq!(d.tick(at(70)), Some(CrashLoopSignal::Recovered));
        assert!(d.is_idle());
        assert_eq!(d.tick(at(80)), None);
        d.record_crash(at(100));
        assert_eq!(
            d.record_crash(at(101)),
            Some(CrashLoopSignal::Started { crashes: 2 })
        );
    }
}
