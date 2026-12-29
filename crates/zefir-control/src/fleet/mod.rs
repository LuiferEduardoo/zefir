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
//! - [`Enrollment`]: the use cases behind `Enroll` (redeem a one-time token,
//!   sign the node's CSR, record the node) and `RenewCertificate`, implemented
//!   by the [`ControlPlane`](crate::app::ControlPlane). Without one, both
//!   answer `UNIMPLEMENTED`.
//!
//! One node holds at most one session: a new one replaces (closes) the old.
//! A node revoked while connected is disconnected at its next heartbeat.
//! The transport (mTLS listener) is wired by the binary; tests serve the same
//! [`FleetServer`] over an in-memory duplex.

mod directory;
mod link;
mod remote;
mod server;
mod sink;

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tonic::Status;
use zefir_domain::ports::IssuedCertificate;
use zefir_domain::{DesiredSnapshot, EnrollClaim, Node, NodeId, NodeRecord};
use zeroize::Zeroizing;

pub use directory::{AgentDirectory, DirectoryEntry, NoDefaultNode};
pub use remote::{RemoteAgent, open_definition};
pub use server::{FleetPorts, FleetServer};
pub use sink::{ProgressPorts, ProgressSink, SnapshotOutcome};

/// What a connected agent said in its `Hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSession {
    /// Its version.
    pub version: String,
    /// What it can do beyond the base protocol
    /// ([`zefir_domain::update::SELF_UPDATE_CAPABILITY`],
    /// [`zefir_domain::backup::BACKUPS_CAPABILITY`],
    /// [`zefir_domain::PATH_ROUTING_CAPABILITY`]).
    pub capabilities: Vec<String>,
}

impl AgentSession {
    /// Whether the agent accepts `UpdateAgent`.
    #[must_use]
    pub fn can_self_update(&self) -> bool {
        self.has(zefir_domain::update::SELF_UPDATE_CAPABILITY)
    }

    /// Whether the agent accepts the backup commands.
    #[must_use]
    pub fn can_back_up(&self) -> bool {
        self.has(zefir_domain::backup::BACKUPS_CAPABILITY)
    }

    /// Whether the agent serves domains with a path.
    #[must_use]
    pub fn can_route_paths(&self) -> bool {
        self.has(zefir_domain::PATH_ROUTING_CAPABILITY)
    }

    fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }
}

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

    /// The client's address, if the transport knows it (failed enrollments
    /// are throttled and audited by address).
    fn peer(&self, _extensions: &tonic::Extensions) -> Option<IpAddr> {
        None
    }
}

/// An agent's `Enroll` request, decoded.
pub struct EnrollmentRequest {
    /// The plaintext one-time token (zeroed on drop, never logged).
    pub token: Zeroizing<String>,
    /// The name and tags the agent asks for.
    pub claim: EnrollClaim,
    /// The node's certificate signing request (PEM).
    pub csr_pem: String,
    /// The agent's version.
    pub agent_version: String,
    /// The client's address, if known.
    pub peer: Option<IpAddr>,
}

impl std::fmt::Debug for EnrollmentRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollmentRequest")
            .field("claim", &self.claim)
            .field("agent_version", &self.agent_version)
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

/// A newly enrolled node and its first certificate.
#[derive(Debug, Clone)]
pub struct Enrolled {
    /// The node, as recorded.
    pub node: Node,
    /// Its certificate.
    pub certificate: IssuedCertificate,
    /// The CA certificate (PEM) the agent trusts from now on.
    pub ca_certificate_pem: String,
}

/// Why an enrollment or a renewal was refused.
#[derive(Debug, Error)]
pub enum EnrollmentError {
    /// The token is unknown, expired or already used. The three cases get one
    /// answer (`PERMISSION_DENIED`) so a caller learns nothing about tokens;
    /// the audit log keeps the reason.
    #[error("invalid enrollment token")]
    Refused,
    /// Too many failed enrollments from this address; retry after the delay
    /// (`RESOURCE_EXHAUSTED`).
    #[error("too many failed enrollments, retry in {} s", .0.as_secs().max(1))]
    Throttled(Duration),
    /// The request is invalid: a name or tags the token does not allow, a
    /// malformed CSR (`INVALID_ARGUMENT`).
    #[error("{0}")]
    Invalid(String),
    /// The node's name is taken (`ALREADY_EXISTS`).
    #[error("{0}")]
    Conflict(String),
    /// Enrollment is not possible right now (`UNAVAILABLE`).
    #[error("{0}")]
    Unavailable(String),
    /// Anything else (`INTERNAL`). Details are logged, never returned.
    #[error("internal error")]
    Internal(String),
}

impl From<EnrollmentError> for Status {
    fn from(err: EnrollmentError) -> Self {
        let message = err.to_string();
        match err {
            EnrollmentError::Refused => Self::permission_denied(message),
            EnrollmentError::Throttled(_) => Self::resource_exhausted(message),
            EnrollmentError::Invalid(_) => Self::invalid_argument(message),
            EnrollmentError::Conflict(_) => Self::already_exists(message),
            EnrollmentError::Unavailable(_) => Self::unavailable(message),
            EnrollmentError::Internal(_) => Self::internal(message),
        }
    }
}

/// The enrollment and renewal use cases (see the [module docs](self)).
#[async_trait]
pub trait Enrollment: Send + Sync {
    /// Redeems the request's token, signs its CSR and records the new node,
    /// which can connect at once with the returned certificate.
    ///
    /// # Errors
    ///
    /// An [`EnrollmentError`].
    async fn enroll(&self, request: EnrollmentRequest) -> Result<Enrolled, EnrollmentError>;

    /// Signs a fresh CSR of `node` (authenticated by its current or previous
    /// certificate): the new certificate becomes current and the current one
    /// stays valid until it expires.
    ///
    /// # Errors
    ///
    /// An [`EnrollmentError`].
    async fn renew(
        &self,
        node: &NodeRecord,
        csr_pem: &str,
        peer: Option<IpAddr>,
    ) -> Result<IssuedCertificate, EnrollmentError>;
}

/// The desired state the Control Plane wants a node to cache, sent as a
/// complete `DesiredSnapshot` right after each `Welcome` (pushes on intent
/// changes go through [`FleetServer::push_desired`]).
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
pub(crate) fn major(version: &str) -> Option<u64> {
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
