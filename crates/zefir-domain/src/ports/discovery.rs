//! The read-only discovery ports of the migration (implemented with bollard,
//! `nginx -T` and `/proc` in `zefir_adapters::discovery`).

use std::net::IpAddr;

use async_trait::async_trait;
use thiserror::Error;

use crate::migration::DiscoveredContainer;

/// Discovery failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DiscoveryError {
    /// The source (the Docker daemon, the `nginx` binary or container) cannot be
    /// reached.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// The source answered with an error (for example `nginx -T` failed).
    #[error("{0}")]
    Failed(String),
    /// The nginx configuration could not be parsed.
    #[error("cannot parse the nginx configuration: {0}")]
    Parse(String),
}

/// Lists the containers Zefir does not manage. Read-only: implementations only
/// list and inspect.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ContainerDiscovery: Send + Sync {
    /// Every container (running or not) without Zefir's managed label.
    async fn unmanaged_containers(&self) -> Result<Vec<DiscoveredContainer>, DiscoveryError>;
}

/// Produces the merged nginx configuration as `nginx -T` prints it. Read-only:
/// `nginx -T` tests the configuration and dumps it, nothing else.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait NginxConfigSource: Send + Sync {
    /// The standard output of `nginx -T`.
    async fn dump(&self) -> Result<String, DiscoveryError>;
}

/// A TCP socket listening on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostListener {
    /// The local address it is bound to (`0.0.0.0` or `::` for every
    /// interface).
    pub address: IpAddr,
    /// The port.
    pub port: u16,
    /// The name of the process owning it (`nginx`, `docker-proxy`, …) when it
    /// can be found (finding another user's process needs root).
    pub process: Option<String>,
}

/// Read-only facts about the host's network: its own addresses (so the
/// [`crate::migration::Planner`] knows which `proxy_pass` addresses reach
/// published ports) and its listening TCP sockets (so the installer knows who
/// holds ports 80, 443, 8443 and 8444).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait HostInspector: Send + Sync {
    /// The host's own unicast addresses, loopback excluded, without
    /// duplicates.
    async fn addresses(&self) -> Result<Vec<IpAddr>, DiscoveryError>;

    /// The TCP sockets in the `LISTEN` state.
    async fn listeners(&self) -> Result<Vec<HostListener>, DiscoveryError>;
}
