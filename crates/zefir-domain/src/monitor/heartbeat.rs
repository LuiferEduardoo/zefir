//! Node liveness from agent heartbeats.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::Duration;

use crate::{NodeName, Timestamp};

/// A change of a node's liveness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LivenessTransition {
    /// No heartbeat for `missed` intervals.
    Lost {
        /// The node.
        node: NodeName,
        /// Its last heartbeat.
        last_seen: Timestamp,
    },
    /// A heartbeat arrived from a node that was lost.
    Restored {
        /// The node.
        node: NodeName,
        /// How long it was silent.
        silent_for: Duration,
    },
}

/// The liveness of one node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeLiveness {
    /// Last heartbeat.
    pub last_seen: Timestamp,
    /// `true` once `missed` intervals passed without a heartbeat.
    pub lost: bool,
}

/// Tracks heartbeats of every node and detects the silent ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatMonitor {
    interval: Duration,
    missed: NonZeroU32,
    nodes: BTreeMap<NodeName, NodeLiveness>,
}

impl HeartbeatMonitor {
    /// Default number of missed intervals before a node is lost.
    pub const DEFAULT_MISSED: NonZeroU32 = NonZeroU32::MIN.saturating_add(2);

    /// A monitor expecting a heartbeat every `interval`; a node is lost after
    /// `missed` intervals without one.
    #[must_use]
    pub fn new(interval: Duration, missed: NonZeroU32) -> Self {
        Self {
            interval,
            missed,
            nodes: BTreeMap::new(),
        }
    }

    /// The silence after which a node is lost.
    #[must_use]
    pub fn deadline(&self) -> Duration {
        self.interval.saturating_mul(self.missed.get())
    }

    /// Records a heartbeat; returns [`LivenessTransition::Restored`] if the node
    /// was lost.
    pub fn beat(&mut self, node: &NodeName, at: Timestamp) -> Option<LivenessTransition> {
        let previous = self.nodes.insert(
            node.clone(),
            NodeLiveness {
                last_seen: at,
                lost: false,
            },
        )?;
        previous.lost.then(|| LivenessTransition::Restored {
            node: node.clone(),
            silent_for: at.duration_since(previous.last_seen),
        })
    }

    /// Marks nodes silent for longer than [`Self::deadline`] as lost; returns each
    /// newly lost node once.
    pub fn check(&mut self, now: Timestamp) -> Vec<LivenessTransition> {
        let deadline = self.deadline();
        self.nodes
            .iter_mut()
            .filter(|(_, l)| !l.lost && now.duration_since(l.last_seen) >= deadline)
            .map(|(node, l)| {
                l.lost = true;
                LivenessTransition::Lost {
                    node: node.clone(),
                    last_seen: l.last_seen,
                }
            })
            .collect()
    }

    /// Every known node and its liveness, by name.
    pub fn nodes(&self) -> impl Iterator<Item = (&NodeName, &NodeLiveness)> {
        self.nodes.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_millis(secs * 1_000)
    }

    #[test]
    fn a_node_is_lost_after_three_missed_intervals_and_restored_once() {
        let node = NodeName::new("prod-1").unwrap();
        let mut m = HeartbeatMonitor::new(Duration::from_secs(5), HeartbeatMonitor::DEFAULT_MISSED);
        assert_eq!(m.beat(&node, at(0)), None);
        assert_eq!(m.check(at(14)), vec![]);
        assert_eq!(m.beat(&node, at(10)), None);
        assert_eq!(m.check(at(24)), vec![]);
        let lost = m.check(at(25));
        assert_eq!(
            lost,
            vec![LivenessTransition::Lost {
                node: node.clone(),
                last_seen: at(10)
            }]
        );
        // Reported once.
        assert_eq!(m.check(at(60)), vec![]);
        assert!(m.nodes().next().unwrap().1.lost);
        assert_eq!(
            m.beat(&node, at(70)),
            Some(LivenessTransition::Restored {
                node,
                silent_for: Duration::from_secs(60)
            })
        );
        assert_eq!(m.check(at(71)), vec![]);
    }

    #[test]
    fn unknown_nodes_are_never_lost() {
        let mut m = HeartbeatMonitor::new(Duration::from_secs(5), NonZeroU32::MIN);
        assert_eq!(m.check(at(1_000)), vec![]);
        assert_eq!(m.deadline(), Duration::from_secs(5));
    }
}
