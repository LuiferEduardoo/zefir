//! Idempotent commands: every mutating command the Control Plane sends to an agent
//! carries a [`CommandId`]; the agent records the outcome of each one it applied, so
//! a replay returns the stored outcome instead of running the command again.

use std::time::Duration;

use crate::{CommandId, Timestamp};

/// A command an agent has applied, with its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedCommand {
    /// The command id chosen by the Control Plane.
    pub id: CommandId,
    /// The command kind (for example `"deploy"` or `"stop"`), for diagnostics.
    pub kind: String,
    /// The serialized outcome, returned as-is when the command is replayed. The
    /// encoding is chosen by the agent; the domain treats it as opaque bytes. It
    /// never contains secret values.
    pub outcome: Vec<u8>,
    /// When the command was applied.
    pub applied_at: Timestamp,
}

impl AppliedCommand {
    /// How long applied commands are remembered. A command replayed after this is
    /// executed again; the Control Plane never retries that late.
    pub const RETENTION: Duration = Duration::from_hours(7 * 24);

    /// Records older than the returned time can be pruned at `now`.
    #[must_use]
    pub fn prune_cutoff(now: Timestamp) -> Timestamp {
        now.saturating_sub(Self::RETENTION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{Clock, ManualClock};

    #[test]
    fn records_are_kept_for_seven_days() {
        let clock = ManualClock::new(Timestamp::EPOCH);
        clock.advance(Duration::from_hours(10 * 24));
        let cutoff = AppliedCommand::prune_cutoff(clock.now());
        assert_eq!(
            clock.now().duration_since(cutoff),
            Duration::from_hours(7 * 24)
        );
        assert_eq!(
            cutoff,
            Timestamp::from_millis(3 * 24 * 60 * 60 * 1_000),
            "a record applied exactly three days after the epoch is the oldest kept"
        );
    }

    #[test]
    fn cutoff_saturates_near_the_epoch_floor() {
        let cutoff = AppliedCommand::prune_cutoff(Timestamp::from_millis(i64::MIN + 1));
        assert_eq!(cutoff, Timestamp::from_millis(i64::MIN));
    }
}
