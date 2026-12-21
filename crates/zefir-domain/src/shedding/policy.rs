//! The per-node shedding policy: when to stop services, when to bring them back.

use std::time::Duration;

use crate::ValidationError;
use crate::monitor::{Sample, names};

/// Host resource pressure at one instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pressure {
    /// Used memory, percent of total.
    pub memory_percent: f64,
    /// CPU usage across all cores, percent.
    pub cpu_percent: f64,
}

impl Pressure {
    /// Reads memory and CPU usage from a host [`Sample`]; `None` if either is
    /// missing.
    #[must_use]
    pub fn from_host_sample(sample: &Sample) -> Option<Self> {
        Some(Self {
            memory_percent: *sample.values.get(names::MEMORY_PERCENT)?,
            cpu_percent: *sample.values.get(names::CPU_PERCENT)?,
        })
    }
}

/// Pressure that, sustained, stops a tier: memory **or** CPU above its level for
/// `sustain`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShedTrigger {
    /// Memory usage above which the tier is at risk, percent.
    pub memory_percent: f64,
    /// CPU usage above which the tier is at risk, percent (`100` never triggers).
    pub cpu_percent: f64,
    /// How long the pressure must last before the tier is stopped.
    pub sustain: Duration,
}

impl ShedTrigger {
    /// `true` when `pressure` exceeds either level.
    #[must_use]
    pub fn exceeded_by(&self, pressure: Pressure) -> bool {
        pressure.memory_percent > self.memory_percent || pressure.cpu_percent > self.cpu_percent
    }
}

/// Calm that, sustained, lets shed services come back: memory **and** CPU below
/// their levels for `sustain`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecoveryRule {
    /// Memory usage below which the node is calm, percent.
    pub memory_percent: f64,
    /// CPU usage below which the node is calm, percent.
    pub cpu_percent: f64,
    /// How long the calm must last before (and between) restores.
    pub sustain: Duration,
}

impl RecoveryRule {
    /// `true` when `pressure` is below both levels.
    #[must_use]
    pub fn satisfied_by(&self, pressure: Pressure) -> bool {
        pressure.memory_percent < self.memory_percent && pressure.cpu_percent < self.cpu_percent
    }
}

/// When a node stops and restores services (Priority Shedding).
///
/// Defaults: stop **expendable** (tier 3) services when memory stays above 85 %
/// (or CPU above 95 %) for 60 s; stop **normal** (tier 2) services when memory
/// stays above 95 % for 30 s while tier 3 is already shed; restore when memory
/// stays below 65 % and CPU below 80 % for 5 minutes, one service every 30 s.
/// Two state changes are at least 2 minutes apart. **Critical** (tier 1)
/// services are never stopped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShedPolicy {
    /// Whether the controller acts at all (it keeps measuring while disabled).
    pub enabled: bool,
    /// When to stop tier 3 (expendable) services.
    pub expendable: ShedTrigger,
    /// When to stop tier 2 (normal) services, once tier 3 is shed.
    pub normal: ShedTrigger,
    /// When to restore shed services.
    pub recovery: RecoveryRule,
    /// Minimum time between two state changes (no flapping).
    pub cooldown: Duration,
    /// Minimum time between two actions (restores are one service per step).
    pub stagger: Duration,
}

impl Default for ShedPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            expendable: ShedTrigger {
                memory_percent: 85.0,
                cpu_percent: 95.0,
                sustain: Duration::from_secs(60),
            },
            normal: ShedTrigger {
                memory_percent: 95.0,
                cpu_percent: 100.0,
                sustain: Duration::from_secs(30),
            },
            recovery: RecoveryRule {
                memory_percent: 65.0,
                cpu_percent: 80.0,
                sustain: Duration::from_mins(5),
            },
            cooldown: Duration::from_mins(2),
            stagger: Duration::from_secs(30),
        }
    }
}

impl ShedPolicy {
    /// Longest accepted duration (sustain, cooldown, stagger).
    pub const MAX_DURATION: Duration = Duration::from_hours(24);

    /// Checks the policy is coherent.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] when:
    /// - a level is not a finite percentage in `(0, 100]`;
    /// - the levels are not ordered `recovery < expendable <= normal` (for memory
    ///   and for CPU): recovery must start strictly below every trigger;
    /// - a duration is zero or longer than [`Self::MAX_DURATION`].
    pub fn validate(&self) -> Result<(), ValidationError> {
        let levels = [
            ("expendable.memory_percent", self.expendable.memory_percent),
            ("expendable.cpu_percent", self.expendable.cpu_percent),
            ("normal.memory_percent", self.normal.memory_percent),
            ("normal.cpu_percent", self.normal.cpu_percent),
            ("recovery.memory_percent", self.recovery.memory_percent),
            ("recovery.cpu_percent", self.recovery.cpu_percent),
        ];
        for (name, value) in levels {
            if !value.is_finite() || value <= 0.0 || value > 100.0 {
                return Err(ValidationError::new(
                    "shed policy",
                    format!("{name}={value}"),
                    "levels are percentages in (0, 100]",
                ));
            }
        }
        let ordered = |recovery: f64, expendable: f64, normal: f64| {
            recovery < expendable && expendable <= normal
        };
        if !ordered(
            self.recovery.memory_percent,
            self.expendable.memory_percent,
            self.normal.memory_percent,
        ) || !ordered(
            self.recovery.cpu_percent,
            self.expendable.cpu_percent,
            self.normal.cpu_percent,
        ) {
            return Err(ValidationError::new(
                "shed policy",
                "levels",
                "expected recovery < expendable <= normal, for memory and for CPU",
            ));
        }
        let durations = [
            ("expendable.sustain", self.expendable.sustain),
            ("normal.sustain", self.normal.sustain),
            ("recovery.sustain", self.recovery.sustain),
            ("cooldown", self.cooldown),
            ("stagger", self.stagger),
        ];
        for (name, value) in durations {
            if value.is_zero() || value > Self::MAX_DURATION {
                return Err(ValidationError::new(
                    "shed policy",
                    format!("{name}={}ms", value.as_millis()),
                    "durations must be positive and at most 24 hours",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Timestamp;

    #[test]
    fn defaults_follow_the_plan_and_are_valid() {
        let policy = ShedPolicy::default();
        policy.validate().unwrap();
        assert!(policy.enabled);
        assert!((policy.expendable.memory_percent - 85.0).abs() < f64::EPSILON);
        assert_eq!(policy.expendable.sustain, Duration::from_secs(60));
        assert!((policy.normal.memory_percent - 95.0).abs() < f64::EPSILON);
        assert_eq!(policy.normal.sustain, Duration::from_secs(30));
        assert!((policy.recovery.memory_percent - 65.0).abs() < f64::EPSILON);
        assert_eq!(policy.recovery.sustain, Duration::from_mins(5));
        assert!(policy.cooldown >= Duration::from_mins(2));
    }

    #[test]
    fn rejects_incoherent_policies() {
        let invalid = [
            |p: &mut ShedPolicy| p.recovery.memory_percent = 85.0,
            |p: &mut ShedPolicy| p.recovery.memory_percent = 90.0,
            |p: &mut ShedPolicy| p.normal.memory_percent = 80.0,
            |p: &mut ShedPolicy| p.recovery.cpu_percent = 96.0,
            |p: &mut ShedPolicy| p.expendable.memory_percent = 101.0,
            |p: &mut ShedPolicy| p.recovery.memory_percent = 0.0,
            |p: &mut ShedPolicy| p.normal.cpu_percent = f64::NAN,
            |p: &mut ShedPolicy| p.cooldown = Duration::ZERO,
            |p: &mut ShedPolicy| p.stagger = Duration::ZERO,
            |p: &mut ShedPolicy| p.recovery.sustain = Duration::from_hours(25),
        ];
        for (i, mutate) in invalid.into_iter().enumerate() {
            let mut policy = ShedPolicy::default();
            mutate(&mut policy);
            assert!(policy.validate().is_err(), "case {i}");
        }
        let mut equal = ShedPolicy::default();
        equal.normal.memory_percent = equal.expendable.memory_percent;
        equal.validate().unwrap();
    }

    #[test]
    fn triggers_use_either_resource_and_recovery_needs_both() {
        let policy = ShedPolicy::default();
        let p = |memory_percent, cpu_percent| Pressure {
            memory_percent,
            cpu_percent,
        };
        assert!(policy.expendable.exceeded_by(p(86.0, 10.0)));
        assert!(policy.expendable.exceeded_by(p(10.0, 96.0)));
        assert!(!policy.expendable.exceeded_by(p(85.0, 95.0)));
        assert!(!policy.normal.exceeded_by(p(90.0, 100.0)));
        assert!(policy.recovery.satisfied_by(p(64.9, 79.9)));
        assert!(!policy.recovery.satisfied_by(p(64.0, 80.0)));
        assert!(!policy.recovery.satisfied_by(p(65.0, 10.0)));
    }

    #[test]
    fn reads_pressure_from_a_host_sample() {
        let sample = Sample {
            at: Timestamp::EPOCH,
            values: [
                (names::MEMORY_PERCENT.to_owned(), 70.0),
                (names::CPU_PERCENT.to_owned(), 20.0),
            ]
            .into(),
        };
        assert_eq!(
            Pressure::from_host_sample(&sample),
            Some(Pressure {
                memory_percent: 70.0,
                cpu_percent: 20.0
            })
        );
        let empty = Sample {
            at: Timestamp::EPOCH,
            values: std::collections::BTreeMap::default(),
        };
        assert_eq!(Pressure::from_host_sample(&empty), None);
    }
}
