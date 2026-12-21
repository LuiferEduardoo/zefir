//! Threshold alarms with hysteresis (disk usage).

/// A change of a [`LevelAlarm`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LevelTransition {
    /// The value rose above the trigger level.
    Raised(f64),
    /// The value fell to or below the clear level.
    Cleared(f64),
}

/// Raises when a value exceeds `trigger` and clears only once it falls to `clear`
/// (lower than `trigger`), so a value hovering around the trigger does not flap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelAlarm {
    trigger: f64,
    clear: f64,
    active: bool,
}

impl LevelAlarm {
    /// An inactive alarm. `clear` is capped at `trigger`.
    #[must_use]
    pub fn new(trigger: f64, clear: f64) -> Self {
        Self {
            trigger,
            clear: clear.min(trigger),
            active: false,
        }
    }

    /// Feeds one observation; returns the transition it caused, if any.
    pub fn observe(&mut self, value: f64) -> Option<LevelTransition> {
        if !self.active && value > self.trigger {
            self.active = true;
            return Some(LevelTransition::Raised(value));
        }
        if self.active && value <= self.clear {
            self.active = false;
            return Some(LevelTransition::Cleared(value));
        }
        None
    }

    /// `true` while raised.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The trigger level.
    #[must_use]
    pub fn trigger(&self) -> f64 {
        self.trigger
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis_prevents_flapping() {
        let mut alarm = LevelAlarm::new(85.0, 80.0);
        assert_eq!(alarm.observe(84.0), None);
        assert_eq!(alarm.observe(85.0), None);
        assert_eq!(alarm.observe(86.0), Some(LevelTransition::Raised(86.0)));
        // Hovering between clear and trigger keeps it raised and silent.
        for v in [84.9, 85.1, 81.0, 90.0] {
            assert_eq!(alarm.observe(v), None);
            assert!(alarm.is_active());
        }
        assert_eq!(alarm.observe(80.0), Some(LevelTransition::Cleared(80.0)));
        assert_eq!(alarm.observe(84.0), None);
        assert!(!alarm.is_active());
    }

    #[test]
    fn clear_level_is_capped_at_the_trigger() {
        let mut alarm = LevelAlarm::new(50.0, 70.0);
        assert!(alarm.observe(60.0).is_some());
        assert_eq!(alarm.observe(55.0), None);
        assert!(matches!(
            alarm.observe(50.0),
            Some(LevelTransition::Cleared(_))
        ));
    }
}
