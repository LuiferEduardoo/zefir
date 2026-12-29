//! A remote node's autonomy: the pieces that let an agent on its own server run
//! from its local database (`agent.db`) and serve the Control Plane over the
//! `zefir.agent.v1` stream (see [`crate::wire`]).
//!
//! - [`LocalWorkloads`]: the [`WorkloadSource`](crate::monitor::WorkloadSource)
//!   of a remote node, built from the cached desired state, so the monitor, the
//!   shedder and the deployer run unchanged while the Control Plane is away.
//! - [`CommandExecutor`]: applies each [`Command`](crate::wire::Command) at most
//!   once. The encoded reply is recorded under its command id, so a replayed id
//!   gets the stored reply without running again; records are pruned after
//!   [`AppliedCommand::RETENTION`](zefir_domain::AppliedCommand::RETENTION).
//! - [`OutboxDeploymentRepository`]: a decorator of the node's deployment
//!   repository that writes a full [`DeploymentSnapshot`](zefir_domain::DeploymentSnapshot)
//!   into the outbox on every change, so the Control Plane learns about remote
//!   deployments even when it was down while they ran.
//! - [`recover_interrupted`]: at startup the agent recovers its own interrupted
//!   deployments (the Control Plane only recovers the local node's).
//! - [`Session`]: the `AgentService.Connect` stream to the Control Plane:
//!   `Hello`, outbox flush and `Ack`, heartbeats, command and query dispatch,
//!   prioritized log streams and reconnects with backoff. The monitor reports
//!   through its [`StreamLink`]; the transport is plugged in with a [`Dial`]
//!   ([`TlsDial`] for a real node: TCP and mutual TLS).
//! - [`AgentConfig`]: the configuration of `zefir-agent run`
//!   (`/etc/zefir/agent.toml`).
//! - [`enroll`]: `zefir-agent enroll`, the first contact pinned to the fleet
//!   CA's fingerprint; [`CertificateRenewer`]: the renewal loop of an enrolled
//!   node, with hot reload of the [`TlsDial`].

mod config;
mod dial;
mod enroll;
mod executor;
mod outbox;
mod recovery;
mod renewal;
mod session;
mod workloads;

#[cfg(test)]
mod tests;

pub use config::{
    AgentConfig, AgentConfigError, ControlPlaneSection, DEFAULT_AGENT_CONFIG_PATH, validate_url,
};
pub use dial::{
    DEFAULT_GRPC_PORT, DialConfigError, KEEPALIVE_INTERVAL, KEEPALIVE_TIMEOUT, TlsDial,
};
pub use enroll::{EnrollError, EnrollOptions, Enrollment, enroll};
pub use executor::{CommandExecutor, ExecutorPorts};
pub use outbox::{OutboxBackupReporter, OutboxDeploymentRepository};
pub use recovery::recover_interrupted;
pub use renewal::{
    CertificateRenewal, CertificateRenewer, GrpcRenewal, RenewError, RenewalConfig, RenewerPorts,
};
pub use session::{
    Dial, MAX_LOG_CHUNK_BYTES, MAX_LOG_STREAMS, Session, SessionConfig, SessionError, SessionPorts,
    SessionStatus, StreamLink,
};
pub use workloads::LocalWorkloads;
