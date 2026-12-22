//! The read-only discovery ports of the migration (implemented with bollard and
//! `nginx -T` in `zefir_adapters::discovery`).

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
