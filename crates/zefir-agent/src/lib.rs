//! # zefir-agent
//!
//! The per-server agent. It owns the runtime truth of a node: it talks to Docker,
//! Caddy and `/proc`, applies desired state, and keeps working on its own when the
//! Control Plane is unreachable.
//!
//! This crate is the application layer: use cases written against the ports of
//! `zefir-domain`, wired to concrete adapters by the binary (or by the Control Plane
//! in all-in-one mode).
//!
//! - [`ServiceManager`]: start, stop, restart, remove a service and keep its proxy
//!   route in sync with its live container.
//! - [`Deployer`]: zero-downtime blue-green deployments with readiness probes,
//!   optional migrations, automatic rollback, crash recovery and image pruning.
//! - [`monitor::Monitor`]: metrics, health checks, crash-loop detection and
//!   heartbeats, reported to the Control Plane through [`monitor::ControlLink`].
//! - [`routes::RouteKeeper`]: converges Caddy to the routes of this node's
//!   services at start and every 15 s, so a Caddy that lost its configuration
//!   gets them back without a redeploy.
//! - [`Shedder`]: Priority Shedding, stopping low-tier services under sustained
//!   memory or CPU pressure and restoring them once the node is calm.
//! - [`backup::BackupRunner`]: database backups and restores, run with the
//!   engine's own tools inside the service's container.
//! - [`node`]: a node's configuration ([`node::NodeConfig`]), its wiring to the
//!   real adapters ([`node::NodeRuntime`]) and the shed-aware operations it serves
//!   ([`node::NodeOps`]).
//! - [`remote`]: a remote node's autonomy: [`remote::LocalWorkloads`] from the
//!   cached desired state, the idempotent [`remote::CommandExecutor`], the
//!   [`remote::OutboxDeploymentRepository`], startup recovery of interrupted
//!   deployments and the [`remote::Session`] with the Control Plane.
//! - [`wire`]: the mapping between the `zefir.agent.v1` protocol and these types,
//!   shared with the Control Plane.
//!
//! The `test-support` feature exports [`testing`]: in-memory doubles of the
//! runtime-facing ports for tests of this crate and its dependents.

pub mod backup;
mod definition;
pub mod deploy;
mod error;
pub mod monitor;
pub mod node;
pub mod remote;
pub mod routes;
pub mod services;
pub mod shedding;
mod spec;
pub mod wire;

#[cfg(any(test, feature = "test-support"))]
pub mod testing;

pub use definition::ServiceDefinition;
pub use deploy::{DeployOptions, DeployPorts, DeployRequest, Deployer, PullPolicy};
pub use error::AgentError;
pub use services::ServiceManager;
pub use shedding::Shedder;
pub use spec::ContainerRole;
