//! The host metrics port (implemented with procfs in milestone M3).

use async_trait::async_trait;
use thiserror::Error;

use crate::Timestamp;

/// A point-in-time snapshot of host resource usage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostMetrics {
    /// When the snapshot was taken.
    pub at: Timestamp,
    /// CPU usage across all cores, `0.0..=100.0`.
    pub cpu_percent: f64,
    /// Total memory in bytes.
    pub memory_total_bytes: u64,
    /// Used memory in bytes (excluding reclaimable caches).
    pub memory_used_bytes: u64,
    /// Total size of the data filesystem in bytes.
    pub disk_total_bytes: u64,
    /// Used space on the data filesystem in bytes.
    pub disk_used_bytes: u64,
    /// Bytes received since boot, all interfaces.
    pub network_rx_bytes: u64,
    /// Bytes sent since boot, all interfaces.
    pub network_tx_bytes: u64,
}

/// Failure to read host metrics.
#[derive(Debug, Error)]
#[error("failed to read host metrics: {0}")]
pub struct MetricsError(pub String);

/// Reads host-level resource usage.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait MetricsSource: Send + Sync {
    /// Takes a snapshot of host resource usage.
    async fn host_metrics(&self) -> Result<HostMetrics, MetricsError>;
}
