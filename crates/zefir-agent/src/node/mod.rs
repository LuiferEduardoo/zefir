//! A node: its configuration, its wiring and the operations it serves.
//!
//! - [`NodeConfig`]: the node-scoped configuration sections (naming, Caddy,
//!   deploy, monitoring, shedding), flattened into the Control Plane's
//!   `zefir.toml` and reused by a standalone agent.
//! - [`NodeRuntime`]: wires the agent of a node to Docker, Caddy, `/proc`, the
//!   prober and the agent database ([`NodeRuntime::build`], waiting for the
//!   Caddy Admin API through [`bootstrap_proxy`]) and starts its
//!   background loops ([`NodeRuntime::spawn`]): monitor, shedder, route
//!   keeper and backup runner.
//! - [`NodeOps`]: every command and query of a node, coordinated with Priority
//!   Shedding. The Control Plane's in-process agent and the remote command
//!   executor are thin wrappers over it, so both paths behave alike.

mod config;
mod ops;
mod runtime;

#[cfg(test)]
mod tests;

pub use config::{
    CaddySection, DEFAULT_ADMIN_SOCKET, DeploySection, MonitoringSection, NodeConfig,
    NodeConfigError, RecoveryInput, ShedPolicyInput, TriggerInput, is_loopback_http,
};
pub use ops::{LogLines, NodeOps, backups_disabled, monitoring_disabled, shedding_disabled};
pub use runtime::{
    AGENT_DB_CONNECTIONS, CADDY_RETRY_MAX, CADDY_RETRY_MIN, NodeBackups, NodeError, NodeLinks,
    NodeRuntime, bootstrap_proxy,
};
