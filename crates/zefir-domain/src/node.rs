//! Nodes: servers running a Zefir agent.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use crate::{NodeId, NodeName, NodeTag, Timestamp, ValidationError};

/// A server managed by Zefir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Identifier.
    pub id: NodeId,
    /// Unique name.
    pub name: NodeName,
    /// Tags used for deploy placement (for example `prod`, `arm64`).
    pub tags: BTreeSet<NodeTag>,
    /// Enrollment time.
    pub created_at: Timestamp,
}

/// A [`Node`] as the Control Plane stores it: with its liveness, its agent's
/// version and its certificates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRecord {
    /// The node.
    pub node: Node,
    /// Its lifecycle and liveness.
    pub status: NodeStatus,
    /// When its agent was last heard from (Control Plane clock), if ever.
    pub last_seen_at: Option<Timestamp>,
    /// `true` for the node the Control Plane runs on (all-in-one mode): its
    /// agent is embedded in the Control Plane process and it has no
    /// certificate. At most one node is local.
    pub local: bool,
    /// The version its agent reported in its last `Hello` (for the local node,
    /// the Control Plane's own version), if it ever connected.
    pub agent_version: Option<String>,
    /// The certificate the node authenticates with; `None` for the local node
    /// and for nodes whose certificate is not issued yet.
    pub certificate: Option<NodeCertificate>,
    /// The certificate it used before its last renewal, still accepted until
    /// it expires.
    pub previous_certificate: Option<NodeCertificate>,
}

impl NodeRecord {
    /// Whether a client certificate whose fingerprint is `fingerprint`
    /// (lowercase hex SHA-256 of the DER certificate) identifies this node at
    /// `now`: it must be the node's current certificate, or its previous one
    /// (kept through a renewal), and not expired. A revoked node is never
    /// authenticated.
    #[must_use]
    pub fn authenticates(&self, fingerprint: &str, now: Timestamp) -> bool {
        !self.status.is_revoked()
            && [&self.certificate, &self.previous_certificate]
                .into_iter()
                .flatten()
                .any(|cert| cert.fingerprint == fingerprint && cert.is_valid_at(now))
    }
}

/// The identity of a node's client certificate, as the Control Plane checks it
/// on every connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCertificate {
    /// SHA-256 fingerprint of the DER certificate, lowercase hex.
    pub fingerprint: String,
    /// When the certificate expires.
    pub not_after: Timestamp,
}

impl NodeCertificate {
    /// Returns `true` if the certificate is still valid at `now`.
    #[must_use]
    pub fn is_valid_at(&self, now: Timestamp) -> bool {
        now < self.not_after
    }
}

/// The lifecycle and liveness of a node, as the Control Plane sees it.
///
/// `Pending → Online ⇄ Offline`, and any state `→ Revoked`, which is terminal: a
/// revoked node never comes back (it must enroll again as a new node).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NodeStatus {
    /// Enrolled, but its agent has never connected.
    #[default]
    Pending,
    /// Its agent holds an open session with the Control Plane.
    Online,
    /// Its agent connected before but has no open session now.
    Offline,
    /// Its certificate was revoked; connections are refused.
    Revoked,
}

impl NodeStatus {
    /// Every status, in lifecycle order.
    pub const ALL: [Self; 4] = [Self::Pending, Self::Online, Self::Offline, Self::Revoked];

    /// Stable string form, used for persistence (`nodes.status`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Online => "online",
            Self::Offline => "offline",
            Self::Revoked => "revoked",
        }
    }

    /// Returns `true` if the node was revoked.
    #[must_use]
    pub const fn is_revoked(self) -> bool {
        matches!(self, Self::Revoked)
    }

    /// Returns `true` if the node can receive commands right now.
    #[must_use]
    pub const fn is_online(self) -> bool {
        matches!(self, Self::Online)
    }

    /// The status after the node's agent opened a session. A revoked node stays
    /// revoked (its session is refused).
    #[must_use]
    pub const fn connected(self) -> Self {
        match self {
            Self::Revoked => Self::Revoked,
            Self::Pending | Self::Online | Self::Offline => Self::Online,
        }
    }

    /// The status after the node's session closed. A node that never connected
    /// stays pending; a revoked node stays revoked.
    #[must_use]
    pub const fn disconnected(self) -> Self {
        match self {
            Self::Pending => Self::Pending,
            Self::Revoked => Self::Revoked,
            Self::Online | Self::Offline => Self::Offline,
        }
    }
}

impl fmt::Display for NodeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NodeStatus {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new(
                    "node status",
                    s,
                    "expected pending, online, offline or revoked",
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_through_strings() {
        for status in NodeStatus::ALL {
            assert_eq!(status.as_str().parse::<NodeStatus>().unwrap(), status);
            assert_eq!(status.to_string(), status.as_str());
        }
        assert!("gone".parse::<NodeStatus>().is_err());
    }

    #[test]
    fn certificates_expire_at_not_after() {
        let cert = NodeCertificate {
            fingerprint: "ab".repeat(32),
            not_after: Timestamp::from_millis(1_000),
        };
        assert!(cert.is_valid_at(Timestamp::from_millis(999)));
        assert!(!cert.is_valid_at(Timestamp::from_millis(1_000)));
    }

    fn record(
        certificate: Option<NodeCertificate>,
        previous: Option<NodeCertificate>,
    ) -> NodeRecord {
        NodeRecord {
            node: Node {
                id: NodeId::generate(),
                name: NodeName::new("edge-1").unwrap(),
                tags: BTreeSet::new(),
                created_at: Timestamp::EPOCH,
            },
            status: NodeStatus::Offline,
            last_seen_at: None,
            local: false,
            agent_version: None,
            certificate,
            previous_certificate: previous,
        }
    }

    fn cert(fingerprint: &str, not_after: i64) -> NodeCertificate {
        NodeCertificate {
            fingerprint: fingerprint.to_owned(),
            not_after: Timestamp::from_millis(not_after),
        }
    }

    #[test]
    fn the_current_and_previous_certificates_authenticate_until_they_expire() {
        let mut node = record(Some(cert("aa", 2_000)), Some(cert("bb", 1_000)));
        let now = Timestamp::from_millis(500);
        assert!(node.authenticates("aa", now));
        assert!(
            node.authenticates("bb", now),
            "the previous one, before it expires"
        );
        assert!(!node.authenticates("cc", now), "an unknown certificate");
        assert!(
            !node.authenticates("AA", now),
            "fingerprints are lowercase hex"
        );

        let later = Timestamp::from_millis(1_500);
        assert!(node.authenticates("aa", later));
        assert!(!node.authenticates("bb", later), "the previous one expired");
        assert!(!node.authenticates("aa", Timestamp::from_millis(2_000)));

        node.status = NodeStatus::Revoked;
        assert!(
            !node.authenticates("aa", now),
            "a revoked node never connects"
        );
    }

    #[test]
    fn a_node_without_a_certificate_never_authenticates() {
        assert!(!record(None, None).authenticates("", Timestamp::EPOCH));
    }

    #[test]
    fn new_nodes_are_pending() {
        assert_eq!(NodeStatus::default(), NodeStatus::Pending);
    }

    #[test]
    fn sessions_toggle_liveness() {
        let online = NodeStatus::Pending.connected();
        assert_eq!(online, NodeStatus::Online);
        assert!(online.is_online());
        let offline = online.disconnected();
        assert_eq!(offline, NodeStatus::Offline);
        assert_eq!(offline.connected(), NodeStatus::Online);
        assert_eq!(NodeStatus::Pending.disconnected(), NodeStatus::Pending);
    }

    #[test]
    fn revocation_is_terminal() {
        let revoked = NodeStatus::Revoked;
        assert!(revoked.is_revoked());
        assert_eq!(revoked.connected(), NodeStatus::Revoked);
        assert_eq!(revoked.disconnected(), NodeStatus::Revoked);
        assert!(!revoked.is_online());
    }
}
