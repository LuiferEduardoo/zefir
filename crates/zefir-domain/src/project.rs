//! Projects group related services and share an isolated Docker network.

use crate::{ProjectId, ProjectName, Timestamp};

/// A group of services (for example an API, a worker and its database).
///
/// Every project gets its own bridge network; services of different projects cannot
/// reach each other unless both are exposed through the edge proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Identifier.
    pub id: ProjectId,
    /// Unique name, used in network and container names.
    pub name: ProjectName,
    /// When `true`, the project network is created as `internal` (no egress to the
    /// internet). Exposed services still reach the outside through the edge network.
    pub internal_network: bool,
    /// Creation time.
    pub created_at: Timestamp,
}

impl Project {
    /// Creates a project with an ordinary (egress-enabled) network.
    #[must_use]
    pub fn new(id: ProjectId, name: ProjectName, created_at: Timestamp) -> Self {
        Self {
            id,
            name,
            internal_network: false,
            created_at,
        }
    }
}
