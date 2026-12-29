//! The agent's outbox: durable, ordered records the agent must deliver to the
//! Control Plane, kept while the Control Plane is unreachable.
//!
//! Every entry gets a strictly increasing [`OutboxSeq`]. The agent flushes entries
//! after each `Hello` and deletes them once the Control Plane acknowledges a
//! sequence number. Heartbeats and metric snapshots are lossy and never go through
//! the outbox.
//!
//! The outbox is bounded ([`OutboxBound`]): when it is full, the oldest monitor
//! events are dropped first, because a deployment snapshot or a backup report is the
//! only record of a remote job the Control Plane will ever get.

use std::fmt;
use std::str::FromStr;

use crate::backup::BackupJob;
use crate::monitor::MonitorEvent;
use crate::{Deployment, DeploymentEvent, Release, Timestamp, ValidationError};

/// The position of an entry in the outbox. Strictly increasing per node; `0` means
/// "no entry".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct OutboxSeq(u64);

impl OutboxSeq {
    /// Before the first entry.
    pub const ZERO: Self = Self(0);

    /// Wraps a sequence number.
    #[must_use]
    pub const fn new(seq: u64) -> Self {
        Self(seq)
    }

    /// Returns the sequence number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for OutboxSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// The full state of one deployment, sent on every change. The Control Plane
/// upserts snapshots, so duplicates and reordering are harmless.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentSnapshot {
    /// The deployment.
    pub deployment: Deployment,
    /// Every event so far, oldest first.
    pub events: Vec<DeploymentEvent>,
    /// Its release (the digest and `deployed_at` change during the deployment).
    pub release: Release,
}

/// What an outbox entry carries.
#[derive(Debug, Clone, PartialEq)]
pub enum OutboxPayload {
    /// A monitoring event.
    Monitor(MonitorEvent),
    /// A deployment changed.
    Deployment(DeploymentSnapshot),
    /// A backup or restore changed.
    BackupJob(BackupJob),
}

impl OutboxPayload {
    /// The kind of this payload.
    #[must_use]
    pub const fn kind(&self) -> OutboxKind {
        match self {
            Self::Monitor(_) => OutboxKind::Monitor,
            Self::Deployment(_) => OutboxKind::Deployment,
            Self::BackupJob(_) => OutboxKind::BackupJob,
        }
    }
}

/// The kind of an outbox entry, without its payload (used for eviction and
/// persisted next to the payload).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutboxKind {
    /// A [`MonitorEvent`]; dropped first when the outbox is full.
    Monitor,
    /// A [`DeploymentSnapshot`]; dropped only when no monitor event is left.
    Deployment,
    /// A [`BackupJob`]; dropped like a deployment.
    BackupJob,
}

impl OutboxKind {
    /// Every kind.
    pub const ALL: [Self; 3] = [Self::Monitor, Self::Deployment, Self::BackupJob];

    /// Stable string form, used for persistence (`outbox_events.kind`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Monitor => "monitor",
            Self::Deployment => "deployment",
            Self::BackupJob => "backup_job",
        }
    }
}

impl fmt::Display for OutboxKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OutboxKind {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new(
                    "outbox kind",
                    s,
                    "expected monitor, deployment or backup_job",
                )
            })
    }
}

/// One durable outbox record.
#[derive(Debug, Clone, PartialEq)]
pub struct OutboxEntry {
    /// Its position.
    pub seq: OutboxSeq,
    /// What it carries.
    pub payload: OutboxPayload,
    /// When it was written.
    pub created_at: Timestamp,
}

/// The size limit of the outbox and which entries make room when it is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboxBound {
    capacity: usize,
}

impl Default for OutboxBound {
    fn default() -> Self {
        Self {
            capacity: Self::DEFAULT_CAPACITY,
        }
    }
}

impl OutboxBound {
    /// The default maximum number of stored entries.
    pub const DEFAULT_CAPACITY: usize = 10_000;

    /// A bound of `capacity` entries.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `capacity` is zero.
    pub fn new(capacity: usize) -> Result<Self, ValidationError> {
        if capacity == 0 {
            return Err(ValidationError::new(
                "outbox capacity",
                "0",
                "must hold at least one entry",
            ));
        }
        Ok(Self { capacity })
    }

    /// The maximum number of stored entries.
    #[must_use]
    pub const fn capacity(self) -> usize {
        self.capacity
    }

    /// How many stored entries must be dropped so that `stored` entries plus
    /// `incoming` new ones fit.
    #[must_use]
    pub const fn overflow(self, stored: usize, incoming: usize) -> usize {
        stored
            .saturating_add(incoming)
            .saturating_sub(self.capacity)
    }

    /// Chooses the stored entries to drop before writing `incoming` new ones: the
    /// oldest monitor events first, then, only if no monitor event is left, the
    /// oldest deployment snapshots and backup reports. Returns their sequence numbers in ascending
    /// order (empty when everything fits).
    #[must_use]
    pub fn evictions(
        self,
        stored: impl IntoIterator<Item = (OutboxSeq, OutboxKind)>,
        incoming: usize,
    ) -> Vec<OutboxSeq> {
        let mut stored: Vec<_> = stored.into_iter().collect();
        let count = self.overflow(stored.len(), incoming);
        if count == 0 {
            return Vec::new();
        }
        stored.sort_unstable_by_key(|&(seq, kind)| (kind != OutboxKind::Monitor, seq));
        let mut evicted: Vec<_> = stored.into_iter().take(count).map(|(seq, _)| seq).collect();
        evicted.sort_unstable();
        evicted
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn seqs(values: &[u64]) -> Vec<OutboxSeq> {
        values.iter().copied().map(OutboxSeq::new).collect()
    }

    #[test]
    fn kind_round_trips_through_strings() {
        for kind in OutboxKind::ALL {
            assert_eq!(kind.as_str().parse::<OutboxKind>().unwrap(), kind);
        }
        assert!("heartbeat".parse::<OutboxKind>().is_err());
    }

    #[test]
    fn payload_reports_its_kind() {
        let event = MonitorEvent::DiskUsage {
            mount: "/".into(),
            used_percent: 91.0,
            threshold: 90.0,
            raised: true,
            at: Timestamp::EPOCH,
        };
        assert_eq!(OutboxPayload::Monitor(event).kind(), OutboxKind::Monitor);
    }

    #[test]
    fn default_capacity_is_ten_thousand() {
        assert_eq!(OutboxBound::default().capacity(), 10_000);
        assert!(OutboxBound::new(0).is_err());
    }

    #[test]
    fn nothing_is_dropped_while_there_is_room() {
        let bound = OutboxBound::new(3).unwrap();
        assert_eq!(bound.overflow(2, 1), 0);
        let stored = [
            (OutboxSeq::new(1), OutboxKind::Monitor),
            (OutboxSeq::new(2), OutboxKind::Monitor),
        ];
        assert_eq!(bound.evictions(stored, 1), Vec::<OutboxSeq>::new());
    }

    #[test]
    fn oldest_monitor_events_make_room_first() {
        let bound = OutboxBound::new(4).unwrap();
        let stored = [
            (OutboxSeq::new(1), OutboxKind::Deployment),
            (OutboxSeq::new(2), OutboxKind::Monitor),
            (OutboxSeq::new(3), OutboxKind::Deployment),
            (OutboxSeq::new(4), OutboxKind::Monitor),
        ];
        assert_eq!(bound.evictions(stored, 1), seqs(&[2]));
        assert_eq!(bound.evictions(stored, 2), seqs(&[2, 4]));
    }

    #[test]
    fn deployments_go_only_when_nothing_else_is_left() {
        let bound = OutboxBound::new(3).unwrap();
        let stored = [
            (OutboxSeq::new(7), OutboxKind::Deployment),
            (OutboxSeq::new(5), OutboxKind::Deployment),
            (OutboxSeq::new(6), OutboxKind::Monitor),
        ];
        assert_eq!(bound.evictions(stored, 2), seqs(&[5, 6]));
    }

    #[test]
    fn an_overfull_outbox_shrinks_back_to_capacity() {
        let bound = OutboxBound::new(2).unwrap();
        let stored = (1..=5).map(|seq| (OutboxSeq::new(seq), OutboxKind::Monitor));
        assert_eq!(bound.evictions(stored, 1), seqs(&[1, 2, 3, 4]));
    }

    fn kind() -> impl Strategy<Value = OutboxKind> {
        prop_oneof![
            Just(OutboxKind::Monitor),
            Just(OutboxKind::Deployment),
            Just(OutboxKind::BackupJob)
        ]
    }

    proptest! {
        #[test]
        fn evictions_respect_the_priority(
            kinds in proptest::collection::vec(kind(), 0..64),
            capacity in 1usize..64,
            incoming in 0usize..4,
        ) {
            let bound = OutboxBound::new(capacity).unwrap();
            let stored: Vec<_> = kinds
                .iter()
                .enumerate()
                .map(|(i, &kind)| (OutboxSeq::new(i as u64 + 1), kind))
                .collect();
            let evicted = bound.evictions(stored.iter().copied(), incoming);
            let expected = bound.overflow(stored.len(), incoming).min(stored.len());
            prop_assert_eq!(evicted.len(), expected);
            prop_assert!(stored.len() - evicted.len() + incoming <= capacity.max(incoming));
            prop_assert!(evicted.windows(2).all(|w| w[0] < w[1]));

            let kind_of = |seq: OutboxSeq| {
                stored.iter().find(|(s, _)| *s == seq).map(|&(_, k)| k).unwrap()
            };
            let kept: Vec<_> = stored.iter().filter(|(s, _)| !evicted.contains(s)).collect();
            // A deployment or a backup is evicted only if every monitor event is.
            let monitor = |k: OutboxKind| k == OutboxKind::Monitor;
            if evicted.iter().any(|&s| !monitor(kind_of(s))) {
                prop_assert!(kept.iter().all(|&&(_, k)| !monitor(k)));
            }
            // Among equals, only the oldest entries are evicted.
            for &seq in &evicted {
                let k = kind_of(seq);
                prop_assert!(kept.iter().all(|&&(s, kk)| monitor(kk) != monitor(k) || s > seq));
            }
        }
    }
}
