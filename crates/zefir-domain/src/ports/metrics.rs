//! The host metrics port (implemented over `/proc` and `statvfs` in
//! `zefir_adapters::host`).

use async_trait::async_trait;
use thiserror::Error;

use crate::Timestamp;

#[allow(clippy::cast_precision_loss)] // Byte counts beyond 2^53 lose precision only.
fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64 * 100.0
    }
}

/// Space usage of one mounted filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskUsage {
    /// Mount point (for example `/`).
    pub mount: String,
    /// Filesystem size, bytes.
    pub total_bytes: u64,
    /// Used space, bytes.
    pub used_bytes: u64,
    /// Space available to unprivileged users, bytes.
    pub available_bytes: u64,
}

impl DiskUsage {
    /// Used space in percent of the space usable by unprivileged users, like
    /// `df` (blocks reserved for root are excluded).
    #[must_use]
    pub fn used_percent(&self) -> f64 {
        percent(
            self.used_bytes,
            self.used_bytes.saturating_add(self.available_bytes),
        )
    }
}

/// A point-in-time snapshot of host resource usage.
#[derive(Debug, Clone, PartialEq)]
pub struct HostMetrics {
    /// When the snapshot was taken.
    pub at: Timestamp,
    /// CPU usage across all cores since the previous snapshot, `0.0..=100.0`
    /// (`0.0` on the first snapshot).
    pub cpu_percent: f64,
    /// Total memory, bytes.
    pub memory_total_bytes: u64,
    /// Used memory (total minus `MemAvailable`), bytes.
    pub memory_used_bytes: u64,
    /// Load average over 1, 5 and 15 minutes.
    pub load_average: [f64; 3],
    /// Usage of each configured mount point.
    pub disks: Vec<DiskUsage>,
    /// Bytes received since boot, physical interfaces.
    pub network_rx_bytes: u64,
    /// Bytes sent since boot, physical interfaces.
    pub network_tx_bytes: u64,
    /// Receive rate since the previous snapshot, bytes per second.
    pub network_rx_bytes_per_sec: f64,
    /// Send rate since the previous snapshot, bytes per second.
    pub network_tx_bytes_per_sec: f64,
    /// Finer-grained figures (CPU modes, swap, per-interface traffic, disk
    /// I/O, processes); zero or absent when the host does not report them.
    pub details: HostDetails,
}

/// The finer-grained part of a host snapshot. Rates are computed between
/// snapshots (zero on the first one); `None` when the source file is
/// unreadable, so a missing figure is never shown as zero.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostDetails {
    /// CPU time in user space (`user + nice`), percent of all CPU time.
    pub cpu_user_percent: f64,
    /// CPU time in the kernel (`system + irq + softirq`), percent.
    pub cpu_system_percent: f64,
    /// CPU time idle while waiting for I/O, percent.
    pub cpu_iowait_percent: f64,
    /// CPU time stolen by the hypervisor, percent.
    pub cpu_steal_percent: f64,
    /// Page cache and buffers, bytes (reclaimable: not part of used memory).
    pub memory_cached_bytes: u64,
    /// Swap space, bytes.
    pub swap_total_bytes: u64,
    /// Swap in use, bytes.
    pub swap_used_bytes: u64,
    /// Traffic of each physical interface, by name.
    pub interfaces: Vec<InterfaceRate>,
    /// Bytes read per second, whole physical disks.
    pub disk_read_bytes_per_sec: Option<f64>,
    /// Bytes written per second, whole physical disks.
    pub disk_write_bytes_per_sec: Option<f64>,
    /// Open file handles, system-wide.
    pub open_fds: Option<u64>,
    /// Processes and threads.
    pub processes: Option<u64>,
    /// Processes and threads currently runnable.
    pub processes_running: Option<u64>,
}

/// Traffic of one network interface since the previous snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct InterfaceRate {
    /// Interface name (`eth0`, `ens3`, …).
    pub name: String,
    /// Bytes received per second.
    pub rx_bytes_per_sec: f64,
    /// Bytes sent per second.
    pub tx_bytes_per_sec: f64,
}

impl HostMetrics {
    /// Used memory in percent.
    #[must_use]
    pub fn memory_percent(&self) -> f64 {
        percent(self.memory_used_bytes, self.memory_total_bytes)
    }
}

/// Failure to read host metrics.
#[derive(Debug, Error)]
#[error("failed to read host metrics: {0}")]
pub struct MetricsError(pub String);

/// Reads host-level resource usage. Rates (CPU, network) are computed between
/// consecutive calls, so implementations keep the previous counters.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait MetricsSource: Send + Sync {
    /// Takes a snapshot of host resource usage.
    async fn host_metrics(&self) -> Result<HostMetrics, MetricsError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_handle_empty_totals() {
        let disk = DiskUsage {
            mount: "/".into(),
            total_bytes: 100,
            used_bytes: 45,
            available_bytes: 45,
        };
        assert!((disk.used_percent() - 50.0).abs() < f64::EPSILON);
        let empty = DiskUsage {
            mount: "/x".into(),
            total_bytes: 0,
            used_bytes: 0,
            available_bytes: 0,
        };
        assert!(empty.used_percent().abs() < f64::EPSILON);
    }
}
