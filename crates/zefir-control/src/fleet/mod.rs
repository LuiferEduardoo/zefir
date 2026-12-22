//! The Control Plane side of remote agents (`zefir.agent.v1`).
//!
//! A remote node's agent keeps one `AgentService.Connect` stream open (see
//! `zefir_agent::remote::Session`). This module serves it:
//!
//! - [`FleetServer`]: the tonic `AgentService`. It authenticates the node from
//!   the transport ([`Authenticate`]; never from the messages), refuses revoked
//!   nodes, the local node (its agent is embedded) and agents of another major
//!   version (`FAILED_PRECONDITION`, before `Welcome`), records the agent
//!   version from `Hello`, and then, for the life of the stream:
//!   - writes liveness to `nodes.status`/`last_seen_at`
//!     ([`NodeRepository`](zefir_domain::ports::NodeRepository)):
//!     `online` with every heartbeat, `offline` when the stream ends, and
//!     forwards heartbeats, metrics and monitor events to the
//!     [`ControlLink`](zefir_agent::monitor::ControlLink) (the
//!     [`MonitoringHub`](crate::monitoring::MonitoringHub));
//!   - hands deployment snapshots to the [`ProgressSink`] and acknowledges each
//!     outbox entry once it is persisted;
//!   - routes replies and log output to the [`RemoteAgent`] waiting for them.
//! - [`RemoteAgent`]: a [`NodeAgent`](crate::agent::NodeAgent) over a node's
//!   session. Commands carry a fresh [`CommandId`](zefir_domain::CommandId);
//!   a command whose session drops before it is answered is sent again, with
//!   the same id, on the node's next session (the agent applies an id at most
//!   once), except `deploy`, whose outcome reaches the Control Plane through the
//!   outbox.
//! - [`ProgressSink`]: upserts the deployment snapshots of remote nodes into
//!   `cp.db` (duplicates and reordering are harmless), recording the sending
//!   node as each deployment's node, and raises the deploy alert of a failed
//!   deployment.
//! - [`AgentDirectory`]: every node the use cases can reach ([`NodeId`] →
//!   [`NodeAgent`](crate::agent::NodeAgent) plus metadata). The local node
//!   (all-in-one mode) is a `nodes` row with `local = 1` and no certificate,
//!   reached through the embedded `InProcessAgent`.
//!
//! One node holds at most one session: a new one replaces (closes) the old.
//! The transport (mTLS listener) is wired by the binary; tests serve the same
//! [`FleetServer`] over an in-memory duplex.

mod directory;
mod link;
mod remote;
mod server;
mod sink;

use std::time::Duration;

use async_trait::async_trait;
use tonic::Status;
use zefir_domain::{DesiredSnapshot, NodeId};

pub use directory::{AgentDirectory, DirectoryEntry, NoDefaultNode};
pub use remote::RemoteAgent;
pub use server::{FleetPorts, FleetServer};
pub use sink::{ProgressPorts, ProgressSink, SnapshotOutcome};

/// Identifies the node behind a `Connect` request from its transport.
///
/// The identity comes only from the connection (the mTLS peer certificate in
/// production, see `docs/multi-server.md`), never from `Hello`.
#[async_trait]
pub trait Authenticate: Send + Sync {
    /// The node the request comes from.
    ///
    /// # Errors
    ///
    /// `UNAUTHENTICATED` (or `PERMISSION_DENIED`) when the connection does not
    /// identify a node.
    async fn authenticate(&self, extensions: &tonic::Extensions) -> Result<NodeId, Status>;
}

/// The desired state the Control Plane wants a node to cache, sent as a
/// complete `DesiredSnapshot` right after each `Welcome`.
#[async_trait]
pub trait DesiredSource: Send + Sync {
    /// The services `node` should know about, with plaintext secrets; `None`
    /// sends nothing.
    ///
    /// # Errors
    ///
    /// A message for the log: the session goes on without a snapshot.
    async fn snapshot(&self, node: NodeId) -> Result<Option<DesiredSnapshot>, String>;
}

/// Tunables of the fleet server and its remote agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetConfig {
    /// The Control Plane version; agents of another major version are refused.
    pub version: String,
    /// How long a new stream may take to send `Hello`.
    pub hello_timeout: Duration,
    /// A session that sends nothing (not even a heartbeat) for this long is
    /// closed and its node marked offline.
    pub idle_timeout: Duration,
    /// How long a query (metrics, health, shedding) waits for its reply.
    pub query_timeout: Duration,
    /// How long a command (other than `deploy`) waits for its reply, across
    /// reconnects.
    pub command_timeout: Duration,
    /// How long `deploy` waits for its reply.
    pub deploy_timeout: Duration,
}

impl Default for FleetConfig {
    /// This crate's version; 10 s for `Hello` and queries; sessions idle after
    /// 30 s (six missed heartbeats); 2 min per command and 1 h per deploy.
    fn default() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            hello_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
            query_timeout: Duration::from_secs(10),
            command_timeout: Duration::from_mins(2),
            deploy_timeout: Duration::from_hours(1),
        }
    }
}

/// The major version of a semver string (`"1.2.3"` → `1`), if it has one.
fn major(version: &str) -> Option<u64> {
    version.trim().split('.').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::major;

    #[test]
    fn majors_come_from_the_first_component() {
        assert_eq!(major("1.2.3"), Some(1));
        assert_eq!(major("0.1.0"), Some(0));
        assert_eq!(major("12"), Some(12));
        assert_eq!(major(""), None);
        assert_eq!(major("v1.2"), None);
    }
}
