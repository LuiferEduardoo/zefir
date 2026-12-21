//! Nodes: servers running a Zefir agent.

use std::collections::BTreeSet;

use crate::{NodeId, NodeName, NodeTag, Timestamp};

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
